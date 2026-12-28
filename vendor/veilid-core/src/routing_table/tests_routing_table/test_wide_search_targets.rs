use super::*;
use crate::tests::*;

fn public_address(last_octet: u8) -> SocketAddress {
    SocketAddress::new(Address::IPV4(Ipv4Addr::new(18, 218, 0, last_octet)), 5150)
}

/// The wide search asks only nodes this node can reach: the closest node over a protocol it
/// does not dial is passed over for one it can
pub async fn test_wide_search_targets_are_reachable() {
    let registry = mock_registry::init("wide_search_targets").await;
    {
        let routing_table = registry.routing_table();
        let controller = routing_table
            .get_specific_routing_domain_controller::<PublicInternetRoutingDomainController>();
        let mut editor = controller.edit();
        editor.set_network_config(RoutingDomainNetworkConfig::new(
            ProtocolType::TCP.into(),
            ProtocolTypeSet::new(),
            AddressTypeSet::all(),
            PUBLIC_INTERNET_CAPABILITIES.iter().copied().collect(),
        ));
        editor.commit();

        let unreachable =
            register_test_relay(&routing_table, vec![DialInfo::udp(public_address(1))]);
        let reachable = register_test_relay(&routing_table, vec![DialInfo::tcp(public_address(2))]);

        let target = unreachable
            .node_ids()
            .get(VALID_CRYPTO_KINDS[0])
            .expect("should have a node id of the best kind")
            .to_hash_coordinate();
        let snapshot = routing_table.snapshot_entries(Timestamp::now(), BucketEntryState::Initial);
        let picked = routing_table
            .get_nodes_closest_to_multiple_hash_coordinates(
                RoutingDomain::PublicInternet,
                &[target],
                &[],
                &snapshot,
            )
            .into_iter()
            .next()
            .flatten()
            .expect("a reachable node should be picked");
        assert_eq!(
            picked.node_ids(),
            reachable.node_ids(),
            "the closest node is reachable only over UDP, which this node does not dial"
        );
    }
    mock_registry::terminate(registry).await;
}
