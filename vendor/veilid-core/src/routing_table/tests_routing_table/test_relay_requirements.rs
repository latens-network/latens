use super::*;
use crate::tests::*;

/// No relay is wanted for WSS, so a public server, which holds no CA certificate and lists no
/// WSS dial info, needs none and goes on to publish
#[cfg(feature = "enable-protocol-wss")]
pub async fn test_relay_requirements_leave_out_wss() {
    let registry = mock_registry::init("rt_relay_requirements_wss").await;
    let routing_table = registry.routing_table();
    let controller = routing_table
        .get_specific_routing_domain_controller::<PublicInternetRoutingDomainController>();

    // With no dial info of its own a node wants a relay for every other protocol
    let wanted: ProtocolTypeSet = controller
        .read_dyn()
        .relay_requirements()
        .need_relay_transports
        .iter()
        .map(|transport| transport.protocol_type())
        .collect();
    assert_eq!(wanted, ProtocolTypeSet::all() - ProtocolType::WSS);

    make_public_internet_direct(&routing_table);
    let mut editor = controller.edit();
    editor.clear_dial_info_details(None, Some(ProtocolType::WSS.into()));
    editor.commit();

    assert!(!controller.read_dyn().relay_requirements().needs_relays());
    assert_eq!(
        controller.state().inbound_stage,
        RoutingDomainInboundStage::NeedsTransportMtus
    );

    mock_registry::terminate(registry).await;
}

/// Relay selection skips a node the compiler would take nothing from, so it stops once no node
/// can meet a wanted requirement instead of trying every node in the table
pub async fn test_compiler_skips_relays_it_cannot_use() {
    let registry = mock_registry::init("rt_relay_compiler_use").await;
    {
        let routing_table = registry.routing_table();
        let address = |n| SocketAddress::new(Address::IPV4(Ipv4Addr::new(8, 8, 4, n)), 5150);
        let ws = |n| {
            DialInfo::try_ws(address(n), format!("ws://8.8.4.{n}:5150/ws")).expect("ws dial info")
        };

        // This node dials out over UDP and TCP
        let first = compile_test_relay(
            &routing_table,
            ProtocolType::UDP | ProtocolType::TCP,
            vec![DialInfo::udp(address(1)), DialInfo::tcp(address(1))],
        )
        .relay_node
        .unfiltered();
        let covered = register_test_relay(&routing_table, vec![DialInfo::udp(address(2))]);
        let undialable = register_test_relay(&routing_table, vec![ws(3)]);
        let has_ws = register_test_relay(&routing_table, vec![DialInfo::udp(address(4)), ws(4)]);

        let cur_ts = Timestamp::now();
        let can_use = |compiler: &RelayCompiler, node: &NodeRef| {
            compiler.can_use_relay(&node.entry().snapshot(routing_table.registry(), cur_ts))
        };
        let apply = |compiler: &mut RelayCompiler, node: &NodeRef| {
            compiler.apply_relay(RoutingDomainRelay::new(
                RoutingDomain::PublicInternet,
                node.clone(),
                RelayKind::Inbound,
            ))
        };

        let mut compiler = routing_table
            .get_specific_routing_domain_controller::<PublicInternetRoutingDomainController>()
            .read_dyn()
            .relay_requirements()
            .make_relay_compiler();
        assert!(can_use(&compiler, &first));
        assert!(apply(&mut compiler, &first));

        // Its only transport is taken, and WS is wanted but not dialable over UDP or TCP
        for node in [&covered, &undialable] {
            assert!(!can_use(&compiler, node));
            assert!(!apply(&mut compiler, node));
        }

        assert!(can_use(&compiler, &has_ws));
        assert!(apply(&mut compiler, &has_ws));
    }
    mock_registry::terminate(registry).await;
}

/// A node that only keeps a NAT mapping open is kept as a ping-only relay that our peer info leaves
/// out, and a node offering nothing leaves the keepalive wanted
pub async fn test_keepalive_only_relay_is_kept() {
    let registry = mock_registry::init("rt_relay_keepalive_only").await;
    {
        let routing_table = registry.routing_table();
        let address = |n| SocketAddress::new(Address::IPV4(Ipv4Addr::new(8, 8, 4, n)), 5150);
        let controller = routing_table
            .get_specific_routing_domain_controller::<PublicInternetRoutingDomainController>();
        let mut editor = controller.edit();
        editor.set_network_config(RoutingDomainNetworkConfig::new(
            ProtocolType::UDP | ProtocolType::TCP,
            ProtocolType::UDP | ProtocolType::TCP,
            AddressTypeSet::all(),
            PUBLIC_INTERNET_CAPABILITIES.iter().copied().collect(),
        ));
        editor.commit();

        // Nothing to relay, one UDP mapping to keep open
        let udp_v4 = TransportType::new(ProtocolType::UDP, AddressType::IPV4);
        let keepalive = (LowLevelProtocolType::UDP, AddressType::IPV4, 5150);
        let base = controller.read_dyn().relay_requirements();
        let requirements = Arc::new(RelayRequirements {
            routing_domain: base.routing_domain,
            low_level_port_info: LowLevelPortInfo {
                low_level_protocol_ports: LowLevelProtocolPorts::from([keepalive]),
                protocol_to_port: ProtocolToPortMapping::from([(
                    udp_v4,
                    (LowLevelProtocolType::UDP, 5150),
                )]),
            },
            dial_info_filter: base.dial_info_filter,
            need_relay_transports: HashSet::new(),
            need_relay_orderings: HashSet::new(),
            need_nat_keepalives: LowLevelProtocolPorts::from([keepalive]),
        });

        let tcp_only = register_test_relay(&routing_table, vec![DialInfo::tcp(address(1))]);
        let udp = register_test_relay(&routing_table, vec![DialInfo::udp(address(2))]);
        let cur_ts = Timestamp::now();
        let can_use = |compiler: &RelayCompiler, node: &NodeRef| {
            compiler.can_use_relay(&node.entry().snapshot(routing_table.registry(), cur_ts))
        };
        let apply = |compiler: &mut RelayCompiler, node: &NodeRef| {
            compiler.apply_relay(RoutingDomainRelay::new(
                RoutingDomain::PublicInternet,
                node.clone(),
                RelayKind::Inbound,
            ))
        };

        let mut compiler = requirements.make_relay_compiler();
        assert!(compiler.compile().is_none());
        assert!(!can_use(&compiler, &tcp_only));
        assert!(!apply(&mut compiler, &tcp_only));
        assert!(compiler.want_nat_keepalives.contains(&keepalive));

        assert!(can_use(&compiler, &udp));
        assert!(apply(&mut compiler, &udp));
        assert!(compiler.want_nat_keepalives.is_empty());
        let relay = &compiler.relays[0];
        assert!(relay.dial_info_details.is_empty());
        assert_eq!(relay.pings.len(), 1);
        assert!(relay.relay_info().is_none());
        assert!(compiler.compile().is_some());
    }
    mock_registry::terminate(registry).await;
}

/// A relay offering both address families is pinged at one address, the only one kept up
pub async fn test_keepalives_reach_one_relay_address() {
    let registry = mock_registry::init("rt_relay_keepalive_addresses").await;
    {
        let v4 = SocketAddress::new(Address::IPV4(Ipv4Addr::new(8, 8, 4, 4)), 5150);
        let v6 = SocketAddress::new(
            Address::IPV6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8844)),
            5150,
        );
        let dial_infos = [v4, v6]
            .into_iter()
            .flat_map(|address| [DialInfo::udp(address), DialInfo::tcp(address)])
            .collect();
        let relay = compile_test_relay(
            &registry.routing_table(),
            ProtocolTypeSet::all(),
            dial_infos,
        );

        // The relay serves both families
        let offered: HashSet<SocketAddress> = relay
            .dial_info_details
            .iter()
            .map(|did| did.dial_info.socket_address())
            .collect();
        assert_eq!(offered, HashSet::from([v4, v6]));

        // One ping per ordering, both at the address that sorts first
        let kept: HashSet<SocketAddress> = relay
            .keepalive_addresses()
            .map(|peer_address| *peer_address.socket_address())
            .collect();
        assert_eq!(kept.len(), 1);
        assert!(kept.is_subset(&offered));
    }
    mock_registry::terminate(registry).await;
}
