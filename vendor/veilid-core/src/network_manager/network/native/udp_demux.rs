use super::protocol::webtransport;
use veilid_tools::AssemblyBuffer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::network_manager) enum DatagramDestination {
    WebTransport,
    RawUdp,
}

type AcceptsDatagram = fn(&[u8]) -> bool;

const SHARED_UDP_PORT_PROTOCOLS: [(AcceptsDatagram, DatagramDestination); 2] = [
    (
        webtransport::accepts_datagram,
        DatagramDestination::WebTransport,
    ),
    (AssemblyBuffer::is_frame, DatagramDestination::RawUdp),
];

pub(in crate::network_manager) fn route_datagram(datagram: &[u8]) -> DatagramDestination {
    for (accepts, destination) in SHARED_UDP_PORT_PROTOCOLS {
        if accepts(datagram) {
            return destination;
        }
    }
    DatagramDestination::RawUdp
}

pub(in crate::network_manager) use demuxer::DemuxerUdpSocket;

pub(in crate::network_manager) mod demuxer {
    use super::super::webtransport_quinn_runtime::EndpointSockets;
    use super::{route_datagram, DatagramDestination};
    use crate::network_manager::network::native::protocol::udp::DemuxedDatagram;
    use std::fmt;
    use std::io::{self, IoSliceMut};
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{ready, Context, Poll};
    use veilid_tools::{keep_udp_fragmentation_options, UdpDfSender, UdpSocketIo};
    use web_transport_quinn::quinn::{
        udp::{RecvMeta, Transmit, UdpSocketState, BATCH_SIZE},
        AsyncUdpSocket, UdpPoller,
    };

    // The kernel coalesces at most UDP_GRO_CNT_MAX datagrams into one receive slot, defined as 64
    // in net/ipv4/udp_offload.c, and quinn-udp reports that same 64 from `gro_segments()` once it
    // turns UDP_GRO on.
    const MAX_GRO_SEGMENTS_PER_SLOT: usize = 64;

    pub(in crate::network_manager) const MAX_DRAIN_BATCHES_PER_POLL: usize = 2;

    pub(in crate::network_manager) const RAW_DEMUX_CHANNEL_DEPTH: usize =
        BATCH_SIZE * MAX_GRO_SEGMENTS_PER_SLOT * MAX_DRAIN_BATCHES_PER_POLL;

    /// Bytes of QUIC data that demuxing compacted to the front of a receive slot.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::network_manager) struct KeptQuicBytes(usize);

    impl KeptQuicBytes {
        pub fn get(self) -> usize {
            self.0
        }

        pub fn is_empty(self) -> bool {
            self.0 == 0
        }
    }

    // quinn's endpoint driver polls `poll_recv` until it returns `Pending`, so waking before
    // yielding keeps the task scheduled and draining resumes on the next poll rather than
    // waiting for fresh socket readiness.
    fn wake_and_yield<T>(cx: &Context) -> Poll<T> {
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    pub(in crate::network_manager) fn demux_slot(
        buf: &mut [u8],
        len: usize,
        stride: usize,
        mut forward: impl FnMut(&[u8]),
    ) -> KeptQuicBytes {
        if stride == 0 || len <= stride {
            return match route_datagram(&buf[..len]) {
                DatagramDestination::WebTransport => KeptQuicBytes(len),
                DatagramDestination::RawUdp => {
                    forward(&buf[..len]);
                    KeptQuicBytes(0)
                }
            };
        }

        let mut kept = 0usize;
        let mut offset = 0usize;
        while offset < len {
            // Only the final segment of a train may be shorter than the stride.
            let end = offset + stride.min(len - offset);
            match route_datagram(&buf[offset..end]) {
                DatagramDestination::WebTransport => {
                    if kept != offset {
                        buf.copy_within(offset..end, kept);
                    }
                    kept += end - offset;
                }
                DatagramDestination::RawUdp => {
                    forward(&buf[offset..end]);
                }
            }
            offset = end;
        }
        KeptQuicBytes(kept)
    }

    pub(in crate::network_manager) struct DemuxerUdpSocket {
        sockets: Arc<EndpointSockets>,
        raw_tx: flume::Sender<DemuxedDatagram>,
    }

    impl fmt::Debug for DemuxerUdpSocket {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("DemuxerUdpSocket")
                .field("sockets", &self.sockets)
                .finish_non_exhaustive()
        }
    }

    impl DemuxerUdpSocket {
        /// `df_sender` is the twin QUIC packets leave through; without one every send goes out on
        /// the shared socket and quinn keeps the endpoint at its initial MTU
        pub fn try_new(
            io: Arc<UdpSocketIo>,
            df_sender: Option<UdpDfSender>,
        ) -> io::Result<(Arc<Self>, flume::Receiver<DemuxedDatagram>)> {
            // quinn-udp forbids fragmentation, so put back the builder's policy for raw veilid UDP
            let state = keep_udp_fragmentation_options(&io, || UdpSocketState::new((&*io).into()))?;
            let sockets = EndpointSockets::try_new(io, state, df_sender)?;
            let (raw_tx, rx) = flume::bounded(RAW_DEMUX_CHANNEL_DEPTH);
            Ok((Arc::new(Self { sockets, raw_tx }), rx))
        }

        /// The sockets, for their owner to shut
        pub fn sockets(&self) -> Arc<EndpointSockets> {
            self.sockets.clone()
        }
    }

    impl AsyncUdpSocket for DemuxerUdpSocket {
        fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
            self.sockets.clone().create_io_poller()
        }

        fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
            self.sockets.try_send(transmit)
        }

        fn poll_recv(
            &self,
            cx: &mut Context,
            bufs: &mut [IoSliceMut<'_>],
            meta: &mut [RecvMeta],
        ) -> Poll<io::Result<usize>> {
            let Some(open) = self.sockets.open() else {
                return Poll::Pending;
            };
            for _ in 0..MAX_DRAIN_BATCHES_PER_POLL {
                ready!(open.poll_recv_ready(cx))?;
                let res = match open.try_recv(bufs, meta) {
                    Ok(res) => res,
                    // Spurious readiness; poll again.
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => return Poll::Ready(Err(e)),
                };

                let mut write = 0usize;
                for i in 0..res {
                    let len = meta[i].len;
                    let stride = meta[i].stride;
                    let addr = meta[i].addr;
                    let kept = demux_slot(&mut bufs[i], len, stride, |datagram| {
                        let _ = self.raw_tx.try_send((addr, datagram.to_vec()));
                    });

                    // quinn re-frames the slot in `stride`-sized chunks, and compaction keeps
                    // the retained bytes in order so the only short segment is still last;
                    // `stride` therefore stays as the kernel reported it.
                    meta[i].len = kept.get();
                    if !kept.is_empty() {
                        if write != i {
                            bufs.swap(write, i);
                            meta.swap(write, i);
                        }
                        write += 1;
                    }
                }

                if write > 0 {
                    return Poll::Ready(Ok(write));
                }
            }
            wake_and_yield(cx)
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.sockets.local_addr())
        }

        fn max_transmit_segments(&self) -> usize {
            self.sockets.max_transmit_segments()
        }

        // quinn-udp turns UDP_GRO on when it wraps the socket and offers no way to turn it
        // back off, so the kernel can coalesce up to `gro_segments()` datagrams into one slot
        // and reporting a smaller number would let it truncate the train.
        fn max_receive_segments(&self) -> usize {
            self.sockets.max_receive_segments()
        }

        // QUIC packets leave through the DF twin, so its answer decides whether quinn probes the
        // path MTU; the shared socket itself may fragment, which would pass a probe in pieces
        fn may_fragment(&self) -> bool {
            self.sockets
                .open()
                .and_then(|open| open.twin_may_fragment())
                .unwrap_or(true)
        }
    }
}
