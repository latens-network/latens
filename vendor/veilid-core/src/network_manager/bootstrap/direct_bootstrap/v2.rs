use super::*;

impl_veilid_log_facility!("net");

/// Bootstrap v2 FOURCC, the reply's first four bytes and the marker a request carries
pub const B02T_MAGIC: &[u8; 4] = b"B02T";

/// Unpacked capnp framing around the reply, the signatures message, each peer and each
/// signature: upper bounds while filling a reply, since packing only shrinks the message
const BOOT_V2_REPLY_FRAMING: usize = 64;
const BOOT_V2_SIGNATURES_FRAMING: usize = 64;
const BOOT_V2_PEER_FRAMING: usize = 32;
const BOOT_V2_SIGNATURE_FRAMING: usize = 24;

impl NetworkManager {
    /// The request a client sends: the magic, then the crypto kinds this node verifies. The
    /// legacy magic in front lets a server of the previous version answer with a reply this
    /// client ignores, instead of banning an unknown tag
    pub fn boot_v2_request_bytes(&self) -> Result<Bytes, RPCError> {
        let mut out = Vec::with_capacity(32);
        let keyed = !self
            .config()
            .network
            .routing_table
            .bootstrap_keys
            .is_empty();
        #[cfg(feature = "enable-bootstrap-v1")]
        if keyed {
            out.extend_from_slice(B01T_MAGIC);
        }
        #[cfg(feature = "enable-bootstrap-v0")]
        if !keyed {
            out.extend_from_slice(BOOT_MAGIC);
        }
        #[cfg(not(any(feature = "enable-bootstrap-v0", feature = "enable-bootstrap-v1")))]
        let _ = keyed;
        out.extend_from_slice(B02T_MAGIC);
        out.extend_from_slice(&encode_boot_v2_request(&VALID_CRYPTO_KINDS)?);
        Ok(Bytes::from(out))
    }

    /// Whether a request's tag and marker ask for a v2 reply
    pub fn is_boot_v2_request(data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }
        if &data[0..4] == B02T_MAGIC {
            return true;
        }
        let legacy = &data[0..4] == BOOT_MAGIC || &data[0..4] == B01T_MAGIC;
        legacy && data.len() >= 8 && &data[4..8] == B02T_MAGIC
    }

    /// The crypto kinds a v2 request asks for that this node has, in the asker's order. A
    /// request naming none, or one too short or malformed to read, asks for every kind
    pub fn boot_v2_requested_crypto_kinds(data: &[u8]) -> Vec<CryptoKind> {
        let start = if data.starts_with(B02T_MAGIC) { 4 } else { 8 };
        let requested = data
            .get(start..)
            .and_then(|rest| decode_boot_v2_request(rest).ok())
            .unwrap_or_default();
        if requested.is_empty() {
            return VALID_CRYPTO_KINDS.to_vec();
        }
        requested
            .into_iter()
            .filter(|ck| VALID_CRYPTO_KINDS.contains(ck))
            .collect()
    }

    /// Build the B02T reply: the held payload bytes, then peers within the message cap, then
    /// this node's signatures over that message, in `crypto_kinds`. Does no I/O; a due
    /// re-check is left to the bootstrap task
    pub fn boot_v2_response(&self, crypto_kinds: &[CryptoKind]) -> Result<Bytes, RPCError> {
        let routing_table = self.routing_table();
        let routing_domain = RoutingDomain::PublicInternet;
        let cur_ts = Timestamp::now();
        let cache = routing_table.get_served_bootstrap_cache(routing_domain);
        if cache.recheck_due(cur_ts) {
            routing_table.request_bootstrap_recheck(routing_domain);
        }
        let payload = cache.served_payload(cur_ts);

        // Own peer info first, then the payload's nodes, then reliable direct nodes
        let mut peers = Vec::<Arc<PeerInfo>>::new();
        let mut seen = HashSet::<NodeId>::new();
        let mut push = |pi: Arc<PeerInfo>| {
            if pi.is_expired(cur_ts) || pi.node_ids().iter().any(|id| seen.contains(id)) {
                return;
            }
            seen.extend(pi.node_ids().iter().cloned());
            peers.push(pi);
        };
        if let Some(pi) = routing_table.get_published_peer_info(routing_domain) {
            push(pi);
        }
        if let Some(payload) = &payload {
            for bsn in payload.payload().bootstrap_nodes() {
                for node_id in bsn.node_ids().iter() {
                    let Some(nr) = routing_table.lookup_node_id(node_id.clone()).ok().flatten()
                    else {
                        continue;
                    };
                    if let Some(pi) = nr.get_peer_info(routing_domain) {
                        push(pi);
                        break;
                    }
                }
            }
        }
        for nr in self.find_bootstrap_nodes_filtered(crypto_kinds, BOOTSTRAP_PEERS_PER_TYPE) {
            if let Some(pi) = nr.get_peer_info(routing_domain) {
                push(pi);
            }
        }

        // Fill up to the cap by estimate, then trim to the encoded truth
        let payload_bytes = payload.as_ref().map(|p| p.bytes().clone());
        let crypto = self.crypto();
        let signing_key_pairs: Vec<KeyPair> = routing_table
            .signing_key_pairs()
            .iter()
            .filter(|kp| crypto_kinds.contains(&kp.kind()))
            .cloned()
            .collect();
        let signatures_cost = BOOT_V2_SIGNATURES_FRAMING
            + signing_key_pairs
                .iter()
                .filter_map(|kp| crypto.get(kp.kind()))
                .map(|vcrypto| BOOT_V2_SIGNATURE_FRAMING + vcrypto.signature_length())
                .sum::<usize>();
        let mut budget = MAX_MESSAGE_SIZE
            .saturating_sub(B02T_MAGIC.len())
            .saturating_sub(payload_bytes.as_ref().map(|b| b.len()).unwrap_or(0))
            .saturating_sub(BOOT_V2_REPLY_FRAMING)
            .saturating_sub(signatures_cost);
        let mut kept = Vec::with_capacity(peers.len().min(MAX_BOOTSTRAP_PEERS));
        for pi in peers {
            let cost = BOOT_V2_PEER_FRAMING
                + pi.node_info_message().len()
                + pi.signatures()
                    .iter()
                    .map(|sig| BOOT_V2_SIGNATURE_FRAMING + sig.ref_value().len())
                    .sum::<usize>();
            if kept.len() >= MAX_BOOTSTRAP_PEERS || cost > budget {
                break;
            }
            budget -= cost;
            kept.push(pi);
        }
        loop {
            let message = encode_boot_v2_response(payload_bytes.as_deref(), &kept)?;
            let signatures = crypto
                .generate_signatures(&message, &signing_key_pairs, |_kp, sig| sig)
                .map_err(RPCError::internal)?;
            let signatures = encode_boot_v2_signatures(&signatures)?;
            let len = B02T_MAGIC.len() + message.len() + signatures.len();
            if len <= MAX_MESSAGE_SIZE || kept.pop().is_none() {
                let mut out = BytesMut::with_capacity(len);
                out.extend_from_slice(B02T_MAGIC);
                out.extend_from_slice(&message);
                out.extend_from_slice(&signatures);
                return Ok(out.freeze());
            }
        }
    }

    /// Direct bootstrap v2 request handler
    #[cfg_attr(
        feature = "instrument",
        instrument(level = "trace", target = "net", skip(self), ret, err, fields(__VEILID_LOG_KEY = self.log_key()))
    )]
    pub async fn handle_boot_v2_request(
        &self,
        flow: Flow,
        data: &[u8],
    ) -> EyreResult<NetworkResult<()>> {
        let crypto_kinds = Self::boot_v2_requested_crypto_kinds(data);
        if crypto_kinds.is_empty() {
            veilid_log!(self debug "B02T request from {:?} asks for no crypto kind this node has", flow);
            return Ok(NetworkResult::value(()));
        }
        let response = self
            .boot_v2_response(&crypto_kinds)
            .map_err(|e| eyre!("B02T response could not be built: {}", e))?;
        veilid_log!(self trace "B02T response: {} bytes", response.len());

        self.send_bootstrap_reply(flow, response).await
    }

    /// Decode a reply's body, the bytes after the magic. Peers that fail to decode are dropped
    /// one at a time; the payload bytes and the signed message are kept exactly as they arrived.
    /// Signatures that fail to decode are dropped together, leaving the reply unsigned
    pub(in crate::network_manager) fn decode_boot_v2_response(
        &self,
        body: &[u8],
    ) -> EyreResult<BootV2Response> {
        let decode_context = RPCDecodeContext {
            registry: self.registry(),
            origin_routing_domain: RoutingDomain::PublicInternet,
        };
        let mut cursor = std::io::Cursor::new(body);
        let reader = capnp::serialize_packed::read_message(
            &mut cursor,
            capnp::message::ReaderOptions::new(),
        )
        .wrap_err("bad B02T response message")?;
        let (signed_message, trailer) = body.split_at(cursor.position() as usize);
        let signatures = match decode_boot_v2_signatures(trailer) {
            Ok(v) => v,
            Err(e) => {
                veilid_log!(self debug "Dropping undecodable B02T signatures: {}", e);
                SignatureGroup::new()
            }
        };
        let reader = reader
            .get_root::<veilid_capnp::boot_v2_response::Reader>()
            .wrap_err("bad B02T response root")?;

        let payload_bytes = reader.get_payload().wrap_err("bad B02T payload")?;
        let payload = (!payload_bytes.is_empty()).then(|| Bytes::copy_from_slice(payload_bytes));

        let peers_reader = reader.get_peers().wrap_err("bad B02T peers")?;
        if peers_reader.len() as usize > MAX_BOOTSTRAP_PEERS {
            bail!("too many peers in B02T response: {}", peers_reader.len());
        }
        let mut peers = Vec::with_capacity(peers_reader.len() as usize);
        for peer_reader in peers_reader {
            match decode_peer_info(&decode_context, &peer_reader) {
                Ok(pi) => peers.push(pi),
                Err(e) => {
                    veilid_log!(self debug "Dropping undecodable bootstrap peer: {}", e);
                }
            }
        }

        Ok(BootV2Response {
            payload,
            peers,
            signed_message: Bytes::copy_from_slice(signed_message),
            signatures,
        })
    }
}

/// Encode a reply message, without the magic, from the payload bytes as held and verified
/// peer infos
fn encode_boot_v2_response(
    payload: Option<&[u8]>,
    peers: &[Arc<PeerInfo>],
) -> Result<Bytes, RPCError> {
    let mut message = ::capnp::message::Builder::new_default();
    let mut builder = message.init_root::<veilid_capnp::boot_v2_response::Builder>();
    builder.set_payload(payload.unwrap_or_default());
    let mut peers_builder = builder.reborrow().init_peers(
        peers
            .len()
            .try_into()
            .map_err(RPCError::map_invalid_format("out of bound error"))?,
    );
    for (i, pi) in peers.iter().enumerate() {
        encode_peer_info(
            &UnverifiedPeerInfo::from_verified(pi),
            &mut peers_builder.reborrow().get(
                i.try_into()
                    .map_err(RPCError::map_invalid_format("out of bound error"))?,
            ),
        )?;
    }
    pack_boot_v2_message(message)
}

/// Canonical packed bytes of a B02T message
fn pack_boot_v2_message(
    message: ::capnp::message::Builder<::capnp::message::HeapAllocator>,
) -> Result<Bytes, RPCError> {
    Ok(
        canonical_message_builder_to_bytes_writer_packed(message, |size| {
            BytesWriter::with_capacity(size)
        })?
        .into_inner()
        .freeze(),
    )
}

/// Encode the request sent after the magic
pub fn encode_boot_v2_request(crypto_kinds: &[CryptoKind]) -> Result<Bytes, RPCError> {
    let mut message = ::capnp::message::Builder::new_default();
    let builder = message.init_root::<veilid_capnp::boot_v2_request::Builder>();
    let mut kinds_builder = builder.init_crypto_kinds(
        crypto_kinds
            .len()
            .try_into()
            .map_err(RPCError::map_invalid_format("out of bound error"))?,
    );
    for (i, ck) in crypto_kinds.iter().enumerate() {
        kinds_builder.set(
            i.try_into()
                .map_err(RPCError::map_invalid_format("out of bound error"))?,
            u32::from(*ck),
        );
    }
    pack_boot_v2_message(message)
}

/// Decode the request after the magic; empty input names no kind
fn decode_boot_v2_request(rest: &[u8]) -> EyreResult<Vec<CryptoKind>> {
    if rest.is_empty() {
        return Ok(vec![]);
    }
    let mut cursor = std::io::Cursor::new(rest);
    let reader =
        capnp::serialize_packed::read_message(&mut cursor, capnp::message::ReaderOptions::new())
            .wrap_err("bad B02T request message")?;
    let reader = reader
        .get_root::<veilid_capnp::boot_v2_request::Reader>()
        .wrap_err("bad B02T request root")?;
    let kinds_reader = reader
        .get_crypto_kinds()
        .wrap_err("bad B02T request kinds")?;
    if kinds_reader.len() as usize > MAX_CRYPTO_KINDS {
        bail!("too many B02T request kinds: {}", kinds_reader.len());
    }
    Ok(kinds_reader
        .iter()
        .map(|ck| CryptoKind::from(ck.to_be_bytes()))
        .collect())
}

/// Encode the signatures sent after a reply message
fn encode_boot_v2_signatures(signatures: &[Signature]) -> Result<Bytes, RPCError> {
    let mut message = ::capnp::message::Builder::new_default();
    let builder = message.init_root::<veilid_capnp::boot_v2_signatures::Builder>();
    let mut sigs_builder = builder.init_signatures(
        signatures
            .len()
            .try_into()
            .map_err(RPCError::map_invalid_format("out of bound error"))?,
    );
    for (i, sig) in signatures.iter().enumerate() {
        encode_signature(
            sig,
            &mut sigs_builder.reborrow().get(
                i.try_into()
                    .map_err(RPCError::map_invalid_format("out of bound error"))?,
            ),
        );
    }
    pack_boot_v2_message(message)
}

/// Decode the signatures after a reply message; empty input is an unsigned reply, and
/// signatures of crypto kinds this node does not know are skipped
fn decode_boot_v2_signatures(trailer: &[u8]) -> EyreResult<SignatureGroup> {
    let mut signatures = SignatureGroup::new();
    if trailer.is_empty() {
        return Ok(signatures);
    }
    let mut cursor = std::io::Cursor::new(trailer);
    let reader =
        capnp::serialize_packed::read_message(&mut cursor, capnp::message::ReaderOptions::new())
            .wrap_err("bad B02T signatures message")?;
    let reader = reader
        .get_root::<veilid_capnp::boot_v2_signatures::Reader>()
        .wrap_err("bad B02T signatures root")?;
    let sigs_reader = reader
        .get_signatures()
        .wrap_err("bad B02T signatures list")?;
    if sigs_reader.len() as usize > MAX_CRYPTO_KINDS {
        bail!("too many B02T signatures: {}", sigs_reader.len());
    }
    for sig_reader in sigs_reader {
        if let Some(sig) = decode_signature(&sig_reader).ignore_ok()? {
            signatures.add(sig);
        }
    }
    Ok(signatures)
}
