use super::*;
use crate::tests::*;

pub(super) fn public_address(n: u8) -> SocketAddress {
    SocketAddress::new(Address::IPV4(Ipv4Addr::new(8, 8, 4, n)), 5150)
}

fn local_address(n: u8) -> SocketAddress {
    SocketAddress::new(Address::IPV4(Ipv4Addr::new(192, 168, 1, n)), 5150)
}

fn ws(n: u8) -> DialInfo {
    DialInfo::try_ws(public_address(n), format!("ws://8.8.4.{n}:5150/ws")).expect("ws dial info")
}

fn inbound_relay_at(n: u8) -> RelayInfo {
    RelayInfo::new(
        Timestamp::now(),
        NodeIdGroup::from(NodeId::new(CRYPTO_KIND_VLD0, BareNodeId::default())),
        ProtocolTypeSet::all(),
        AddressTypeSet::all(),
        vec![DialInfoDetail {
            class: DialInfoClass::Direct,
            dial_info: DialInfo::udp(public_address(n)),
        }],
        RelayKind::Inbound,
        TransportMtus::default(),
    )
}

/// Register the node holding `keys` in `routing_domain`, with direct dial info and relays
pub(super) fn register_node(
    routing_table: &RoutingTable,
    routing_domain: RoutingDomain,
    keys: &(Vec<CryptoInfo>, SecretKeyGroup),
    dial_infos: Vec<DialInfo>,
    relays: Vec<RelayInfo>,
) -> NodeRef {
    let dial_info_details = dial_infos
        .into_iter()
        .map(|dial_info| DialInfoDetail {
            class: DialInfoClass::Direct,
            dial_info,
        })
        .collect();
    let node_info = NodeInfo::new(
        Timestamp::new(0),
        vec![ENVELOPE_VERSION_ENV0],
        keys.0.clone(),
        PUBLIC_INTERNET_CAPABILITIES.to_vec(),
        ProtocolTypeSet::new(),
        AddressTypeSet::new(),
        dial_info_details,
        relays,
        TransportMtus::default(),
        None,
    );
    let peer_info =
        PeerInfo::try_new_from_node_info(routing_table, routing_domain, &keys.1, node_info)
            .expect("should build signed peer info");
    routing_table
        .register_node_with_peer_info(Arc::new(UnverifiedPeerInfo::from_verified(&peer_info)))
        .expect("should register peer info")
        .unfiltered()
}

/// Our outbound protocols in both routing domains; LocalNetwork covers 192.168.1.0/24
pub(super) fn configure_own_node(routing_table: &RoutingTable, outbound: ProtocolTypeSet) {
    let public_internet = routing_table
        .get_specific_routing_domain_controller::<PublicInternetRoutingDomainController>();
    let mut editor = public_internet.edit();
    editor.set_network_config(RoutingDomainNetworkConfig::new(
        outbound,
        ProtocolType::UDP | ProtocolType::TCP,
        AddressTypeSet::all(),
        PUBLIC_INTERNET_CAPABILITIES.iter().copied().collect(),
    ));
    editor.commit();

    let local_network = routing_table
        .get_specific_routing_domain_controller::<LocalNetworkRoutingDomainController>();
    let mut editor = local_network.edit();
    editor.set_interface_addresses(vec![IfAddr::V4(Ifv4Addr {
        ip: Ipv4Addr::new(192, 168, 1, 1),
        netmask: Ipv4Addr::new(255, 255, 255, 0),
        broadcast: None,
    })]);
    editor.set_network_config(RoutingDomainNetworkConfig::new(
        outbound,
        ProtocolType::UDP | ProtocolType::TCP,
        AddressTypeSet::all(),
        LOCAL_NETWORK_CAPABILITIES.iter().copied().collect(),
    ));
    editor.commit();
}

/// Take a snapshot and check it against an Advisory lookup for every peer and routing domain;
/// returns whether each peer is contactable, by name and routing domain
fn check_parity(
    routing_table: &RoutingTable,
    peers: &[(&'static str, &NodeRef)],
    phase: &str,
) -> BTreeMap<(&'static str, RoutingDomain), bool> {
    let network_manager = routing_table.network_manager();
    let transport_stats = network_manager.transport_stats();
    let snapshot = routing_table.snapshot_entries(Timestamp::now(), BucketEntryState::Punished);
    let mut out = BTreeMap::new();
    for (name, node_ref) in peers {
        let snap = snapshot
            .entries()
            .iter()
            .find(|snap| snap.node_ref.same_entry(*node_ref))
            .unwrap_or_else(|| panic!("{phase}: {name} should be in the snapshot"));
        for routing_domain in RoutingDomainSet::all() {
            assert_eq!(
                snap.has_contact_method(routing_domain).is_some(),
                snap.get_peer_info(routing_domain).is_some(),
                "{phase}: {name} in {routing_domain:?} is computed exactly where it has peer info"
            );
            let advisory = matches!(
                network_manager.get_node_contact_method(
                    node_ref.routing_domain_filtered(routing_domain),
                    ContactMethodIntent::Advisory
                ),
                Ok(NodeContactMethodResult::Resolved(_))
            );
            let contactable = snap.is_contactable(routing_domain, transport_stats);
            assert_eq!(
                contactable, advisory,
                "{phase}: {name} in {routing_domain:?}: snapshot and Advisory lookup disagree"
            );
            if !transport_stats.is_enforcing(routing_domain) {
                assert_eq!(
                    snap.has_contact_method(routing_domain) == Some(true),
                    advisory,
                    "{phase}: {name} in {routing_domain:?}: has_contact_method and Advisory lookup disagree"
                );
            }
            out.insert((*name, routing_domain), contactable);
        }
    }
    out
}

/// The snapshot's per-domain contact answer matches an Advisory contact method lookup with no
/// tick between registration and snapshot, after our own peer info changes, after transport
/// evidence is cleared, and with one of our transports suppressed
pub async fn test_snapshot_contact_methods_match_advisory() {
    info!("--- test_snapshot_contact_methods_match_advisory ---");
    let registry = mock_registry::init("rt_contact_method_parity").await;
    // Node refs must go before the registry: a dropped ref queues a bucket kick
    {
        let routing_table = registry.routing_table();
        configure_own_node(&routing_table, ProtocolType::UDP | ProtocolType::TCP);

        let direct = register_node(
            &routing_table,
            RoutingDomain::PublicInternet,
            &fix_node_keys(),
            vec![DialInfo::udp(public_address(1))],
            vec![],
        );
        let relayed = register_node(
            &routing_table,
            RoutingDomain::PublicInternet,
            &fix_node_keys(),
            vec![],
            vec![inbound_relay_at(2)],
        );
        let ws_only = register_node(
            &routing_table,
            RoutingDomain::PublicInternet,
            &fix_node_keys(),
            vec![ws(3)],
            vec![],
        );
        let split_keys = fix_node_keys();
        let split = register_node(
            &routing_table,
            RoutingDomain::PublicInternet,
            &split_keys,
            vec![DialInfo::tcp(public_address(4))],
            vec![],
        );
        let split_local = register_node(
            &routing_table,
            RoutingDomain::LocalNetwork,
            &split_keys,
            vec![DialInfo::udp(local_address(4))],
            vec![],
        );
        assert!(
            split.same_entry(&split_local),
            "both peer infos land on one entry"
        );
        let dual = register_node(
            &routing_table,
            RoutingDomain::PublicInternet,
            &fix_node_keys(),
            vec![
                DialInfo::udp(public_address(5)),
                DialInfo::tcp(public_address(5)),
            ],
            vec![],
        );
        let peers = [
            ("direct", &direct),
            ("relayed", &relayed),
            ("ws_only", &ws_only),
            ("split", &split),
            ("dual", &dual),
        ];
        let pi = RoutingDomain::PublicInternet;
        let ln = RoutingDomain::LocalNetwork;

        let registered = check_parity(&routing_table, &peers, "registered");
        assert!(registered[&("direct", pi)]);
        assert!(registered[&("relayed", pi)]);
        assert!(!registered[&("ws_only", pi)]);
        assert!(registered[&("split", pi)]);
        assert!(registered[&("split", ln)]);
        assert!(registered[&("dual", pi)]);
        assert!(!registered[&("direct", ln)]);

        configure_own_node(&routing_table, ProtocolType::TCP.into());
        let tcp_only = check_parity(&routing_table, &peers, "own peer info changed");
        assert!(!tcp_only[&("direct", pi)]);
        assert!(!tcp_only[&("relayed", pi)]);
        assert!(tcp_only[&("split", pi)]);
        assert!(!tcp_only[&("split", ln)]);
        assert!(tcp_only[&("dual", pi)]);

        routing_table.clear_all_transport_evidence();
        assert_eq!(
            check_parity(&routing_table, &peers, "transport evidence cleared"),
            tcp_only
        );

        // Suppress our UDP/IPv4 in PublicInternet with enforcement armed
        configure_own_node(&routing_table, ProtocolType::UDP | ProtocolType::TCP);
        let network_manager = routing_table.network_manager();
        let transport_stats = network_manager.transport_stats();
        let udp4 = TransportType::new(ProtocolType::UDP, AddressType::IPV4);
        for n in 0..TRANSPORT_STATS_MIN_SAMPLES {
            let peer = public_address(100 + (n % TRANSPORT_STATS_MIN_DISTINCT_PEERS) as u8);
            transport_stats.record_send(pi, udp4, peer, TransportSendOutcome::FailedToSend);
        }
        transport_stats.set_enforcing(pi, true);
        assert!(transport_stats.verdict(pi, udp4).is_deprioritized());
        let suppressed = check_parity(&routing_table, &peers, "udp4 suppressed");
        assert!(!suppressed[&("direct", pi)]);
        assert!(!suppressed[&("relayed", pi)]);
        assert!(suppressed[&("split", pi)]);
        assert!(suppressed[&("split", ln)]);
        assert!(suppressed[&("dual", pi)]);
    }
    mock_registry::terminate(registry).await;
}
