use super::*;
use crate::tests::*;

fn address(n: u8) -> SocketAddress {
    SocketAddress::new(Address::IPV4(Ipv4Addr::new(8, 8, 4, n)), 5150)
}

fn ws(n: u8) -> DialInfo {
    DialInfo::try_ws(address(n), format!("ws://8.8.4.{n}:5150/ws")).expect("ws dial info")
}

fn inbound_relay_at(n: u8) -> RelayInfo {
    RelayInfo::new(
        Timestamp::now(),
        NodeIdGroup::from(NodeId::new(CRYPTO_KIND_VLD0, BareNodeId::default())),
        ProtocolTypeSet::all(),
        AddressTypeSet::all(),
        vec![DialInfoDetail {
            class: DialInfoClass::Direct,
            dial_info: DialInfo::udp(address(n)),
        }],
        RelayKind::Inbound,
        TransportMtus::default(),
    )
}

/// A node with direct dial info at each of `dial_infos` behind `relays`, registered in PublicInternet
fn register_node(
    routing_table: &RoutingTable,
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
    let (crypto_info_list, secret_keys) = fix_node_keys();
    let node_info = NodeInfo::new(
        Timestamp::new(0),
        vec![ENVELOPE_VERSION_ENV0],
        crypto_info_list,
        PUBLIC_INTERNET_CAPABILITIES.to_vec(),
        ProtocolTypeSet::new(),
        AddressTypeSet::new(),
        dial_info_details,
        relays,
        TransportMtus::default(),
        None,
    );
    let peer_info = PeerInfo::try_new_from_node_info(
        routing_table,
        RoutingDomain::PublicInternet,
        &secret_keys,
        node_info,
    )
    .expect("should build signed peer info");
    routing_table
        .register_node_with_peer_info(Arc::new(UnverifiedPeerInfo::from_verified(&peer_info)))
        .expect("should register peer info")
        .unfiltered()
}

/// PublicInternet (live, live_external) entry counts over every crypto kind
fn live_counts(routing_table: &RoutingTable) -> (usize, usize) {
    routing_table.refresh_summaries(RoutingDomainSet::empty());
    let entry_summary = routing_table
        .get_specific_routing_domain_controller::<PublicInternetRoutingDomainController>()
        .read_dyn()
        .get_entry_summary();
    entry_summary
        .per_crypto_kind
        .values()
        .fold((0, 0), |(live, live_external), detail| {
            (
                live + detail.live.any_capabilities,
                live_external + detail.live_external.any_capabilities,
            )
        })
}

/// An entry this node has no contact method to stays live but leaves the tested-node basis, one
/// reached only through its relay stays in it, and a summary computes a pending recompute first
pub async fn test_live_external_counts_contactable_entries() {
    info!("--- test_live_external_counts_contactable_entries ---");
    let registry = mock_registry::init("rt_live_external_contactable").await;
    // Node refs must go before the registry: a dropped ref queues a bucket kick
    {
        let routing_table = registry.routing_table();

        // This node dials out over UDP and TCP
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

        let _direct = register_node(&routing_table, vec![DialInfo::udp(address(1))], vec![]);
        let _relayed = register_node(&routing_table, vec![], vec![inbound_relay_at(2)]);
        let _undialable = register_node(&routing_table, vec![ws(3)], vec![]);
        let cur_ts = Timestamp::now();
        routing_table
            .update_cm_viability_task_routine(StopSource::new().token(), cur_ts, cur_ts)
            .expect("should compute contact method viability");
        let _undialable_late = register_node(&routing_table, vec![ws(4)], vec![]);

        assert_eq!(live_counts(&routing_table), (4, 2));
    }
    mock_registry::terminate(registry).await;
}

/// Clearing transport evidence after one of our own address changes resets viability, so the next
/// recompute must run instead of every entry reading contactable
pub async fn test_evidence_clear_recomputes_viability() {
    let registry = mock_registry::init("rt_evidence_clear_viability").await;
    {
        let routing_table = registry.routing_table();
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

        let _direct = register_node(&routing_table, vec![DialInfo::udp(address(1))], vec![]);
        let _undialable = register_node(&routing_table, vec![ws(2)], vec![]);
        let recompute = || {
            let cur_ts = Timestamp::now();
            routing_table
                .update_cm_viability_task_routine(StopSource::new().token(), cur_ts, cur_ts)
                .expect("should compute contact method viability");
        };
        recompute();
        assert_eq!(live_counts(&routing_table), (2, 1));

        routing_table.clear_all_transport_evidence();
        assert!(routing_table.take_cm_viability_dirty());
        recompute();
        assert_eq!(live_counts(&routing_table), (2, 1));
    }
    mock_registry::terminate(registry).await;
}
