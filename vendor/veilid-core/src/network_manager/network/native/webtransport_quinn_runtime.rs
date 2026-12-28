use super::*;
use std::io::{self, IoSliceMut};
use std::task::{ready, Context, Poll};
use std::time::Instant;
use web_transport_quinn::quinn::{
    self,
    udp::{RecvMeta, Transmit, UdpSocketState},
    AsyncTimer, AsyncUdpSocket, Runtime, UdpPoller,
};

pub(in crate::network_manager) fn veilid_quinn_runtime() -> Arc<dyn Runtime> {
    Arc::new(VeilidQuinnRuntime)
}

pub(in crate::network_manager) fn veilid_quinn_client_endpoint(
    addr: SocketAddr,
) -> io::Result<quinn::Endpoint> {
    let socket = std::net::UdpSocket::bind(addr)?;
    quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        None,
        socket,
        veilid_quinn_runtime(),
    )
}

#[expect(
    clippy::disallowed_methods,
    reason = "quinn's Runtime trait hands deadlines as Instant, so converting one needs the raw monotonic clock"
)]
fn raw_deadline(deadline: Instant) -> u64 {
    get_raw_timestamp()
        + deadline
            .saturating_duration_since(Instant::now())
            .as_micros() as u64
}

#[derive(Debug)]
struct VeilidQuinnRuntime;

impl Runtime for VeilidQuinnRuntime {
    fn new_timer(&self, deadline: Instant) -> Pin<Box<dyn AsyncTimer>> {
        Box::pin(VeilidQuinnTimer(sleep_until(raw_deadline(deadline))))
    }

    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) {
        spawn_detached("quinn driver", future);
    }

    fn wrap_udp_socket(&self, socket: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        Ok(Arc::new(VeilidQuinnUdpSocket::try_new(socket)?))
    }
}

#[derive(Debug)]
struct VeilidQuinnTimer(SleepUntil);

impl AsyncTimer for VeilidQuinnTimer {
    fn reset(mut self: Pin<&mut Self>, deadline: Instant) {
        self.0.reset(raw_deadline(deadline));
    }

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<()> {
        Pin::new(&mut self.0).poll(cx)
    }
}

/// The don't-fragment twin QUIC packets leave through, with its own quinn-udp state
struct DfTwin {
    sender: UdpDfSender,
    state: UdpSocketState,
}

/// One endpoint's socket, and the DF twin its QUIC packets leave through where it has one
pub(in crate::network_manager) struct OpenSockets {
    /// Receives, and sends where there is no twin
    io: Arc<UdpSocketIo>,
    /// quinn-udp state of `io`
    state: UdpSocketState,
    /// Sends, where the socket has one
    df: Option<DfTwin>,
}

impl OpenSockets {
    fn send_socket(&self) -> (&UdpSocketIo, &UdpSocketState) {
        match &self.df {
            Some(df) => (df.sender.io(), &df.state),
            None => (&self.io, &self.state),
        }
    }

    /// Poll for readability, one task at a time
    pub fn poll_recv_ready(&self, cx: &mut Context) -> Poll<io::Result<()>> {
        self.io.poll_recv_ready(cx)
    }

    /// One nonblocking batch receive, `WouldBlock` where the readiness was spurious
    pub fn try_recv(
        &self,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> io::Result<usize> {
        self.io.try_io(Interest::READABLE, || {
            self.state.recv((&*self.io).into(), bufs, meta)
        })
    }

    /// Whether the receiving socket's own sends may be fragmented, by quinn-udp's account
    pub fn io_may_fragment(&self) -> bool {
        self.state.may_fragment()
    }

    /// Whether the twin's sends may be fragmented, where there is a twin
    pub fn twin_may_fragment(&self) -> Option<bool> {
        self.df.as_ref().map(|df| df.state.may_fragment())
    }
}

/// The sockets a quinn endpoint uses, which `shut` closes while quinn still holds the endpoint
/// (until every connection drains, up to the idle timeout); then receives stay pending and sends
/// are discarded
pub(in crate::network_manager) struct EndpointSockets {
    /// The sockets with the stop source of the writable waits on them, until `shut`
    sockets: RwLock<Option<(Arc<OpenSockets>, StopSource)>>,
    /// Bound address, which quinn can ask for after `shut`
    local_addr: SocketAddr,
}

impl fmt::Debug for EndpointSockets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointSockets")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl EndpointSockets {
    /// `state` is quinn-udp's for `io`, and `df_sender` the twin QUIC packets leave through
    pub fn try_new(
        io: Arc<UdpSocketIo>,
        state: UdpSocketState,
        df_sender: Option<UdpDfSender>,
    ) -> io::Result<Arc<Self>> {
        let local_addr = io.local_addr()?;
        let df = df_sender
            .map(|sender| {
                let state = UdpSocketState::new(sender.io().into())?;
                Ok::<_, io::Error>(DfTwin { sender, state })
            })
            .transpose()?;
        let open = Arc::new(OpenSockets { io, state, df });
        Ok(Arc::new(Self {
            sockets: RwLock::new(Some((open, StopSource::new()))),
            local_addr,
        }))
    }

    /// Close the sockets. Their port is free once the caller has dropped its own handles to them
    pub fn shut(&self) {
        drop(self.sockets.write().take());
    }

    /// The sockets, or `None` after `shut`, which waits for the guard to drop
    pub fn open(&self) -> Option<MappedRwLockReadGuard<'_, OpenSockets>> {
        RwLockReadGuard::try_map(self.sockets.read(), |sockets| {
            sockets.as_ref().map(|(open, _)| &**open)
        })
        .ok()
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(UdpWritablePoller::new(move || {
            let this = self.clone();
            async move {
                let waiting = this
                    .sockets
                    .read()
                    .as_ref()
                    .map(|(open, shut)| (open.clone(), shut.token()));
                let Some((open, shut_token)) = waiting else {
                    return Ok(());
                };
                // This wait holds the sockets, and a stalled interface never turns writable
                match open.send_socket().0.writable().timeout_at(shut_token).await {
                    Ok(res) => res,
                    Err(_) => Ok(()),
                }
            }
        }))
    }

    pub fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let Some(open) = self.open() else {
            return Ok(());
        };
        let (io, state) = open.send_socket();
        io.try_io(Interest::WRITABLE, || state.send(io.into(), transmit))
    }

    pub fn max_transmit_segments(&self) -> usize {
        self.open()
            .map_or(1, |open| open.send_socket().1.max_gso_segments())
    }

    pub fn max_receive_segments(&self) -> usize {
        self.open().map_or(1, |open| open.state.gro_segments())
    }
}

#[derive(Debug)]
pub(in crate::network_manager) struct VeilidQuinnUdpSocket {
    sockets: Arc<EndpointSockets>,
}

impl VeilidQuinnUdpSocket {
    fn try_new(socket: std::net::UdpSocket) -> io::Result<Self> {
        Self::try_from_io(Arc::new(UdpSocketIo::from_std(socket)?))
    }

    /// Wraps a socket the caller keeps a handle to, for sends beside quinn's
    pub(in crate::network_manager) fn try_from_io(io: Arc<UdpSocketIo>) -> io::Result<Self> {
        let state = UdpSocketState::new((&*io).into())?;
        Ok(Self {
            sockets: EndpointSockets::try_new(io, state, None)?,
        })
    }

    /// The sockets, for their owner to shut
    pub(in crate::network_manager) fn sockets(&self) -> Arc<EndpointSockets> {
        self.sockets.clone()
    }
}

impl AsyncUdpSocket for VeilidQuinnUdpSocket {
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
        loop {
            ready!(open.poll_recv_ready(cx))?;
            match open.try_recv(bufs, meta) {
                Ok(res) => return Poll::Ready(Ok(res)),
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.sockets.local_addr())
    }

    fn max_transmit_segments(&self) -> usize {
        self.sockets.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.sockets.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.sockets
            .open()
            .is_none_or(|open| open.io_may_fragment())
    }
}

pub(in crate::network_manager) struct UdpWritablePoller<MakeFut> {
    make_fut: MakeFut,
    fut: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>>,
}

impl<MakeFut, Fut> UdpWritablePoller<MakeFut>
where
    MakeFut: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = io::Result<()>> + Send + Sync + 'static,
{
    pub fn new(make_fut: MakeFut) -> Self {
        Self {
            make_fut,
            fut: None,
        }
    }
}

impl<MakeFut> fmt::Debug for UdpWritablePoller<MakeFut> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UdpWritablePoller").finish_non_exhaustive()
    }
}

impl<MakeFut, Fut> UdpPoller for UdpWritablePoller<MakeFut>
where
    MakeFut: Fn() -> Fut + Send + Sync + Unpin + 'static,
    Fut: Future<Output = io::Result<()>> + Send + Sync + 'static,
{
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.fut.is_none() {
            this.fut = Some(Box::pin((this.make_fut)()));
        }
        let result = this.fut.as_mut().unwrap().as_mut().poll(cx);
        if result.is_ready() {
            this.fut = None;
        }
        result
    }
}
