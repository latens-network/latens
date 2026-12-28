use super::test_contact_method_parity::{configure_own_node, public_address, register_node};
use super::*;
use crate::tests::*;

/// A node id punished before its entry exists is punished once the entry is registered
pub async fn test_punish_before_register() {
    info!("--- test_punish_before_register ---");
    let registry = mock_registry::init("rt_punish_before_register").await;
    // Node refs must go before the registry: a dropped ref queues a bucket kick
    {
        let routing_table = registry.routing_table();
        configure_own_node(&routing_table, ProtocolType::UDP | ProtocolType::TCP);

        let keys = fix_node_keys();
        let public_key = NodeInfo::new(
            Timestamp::new(0),
            vec![ENVELOPE_VERSION_ENV0],
            keys.0.clone(),
            vec![],
            ProtocolTypeSet::new(),
            AddressTypeSet::new(),
            vec![],
            vec![],
            TransportMtus::default(),
            None,
        )
        .public_keys()[0]
            .clone();
        let node_id = routing_table
            .generate_node_id(&public_key)
            .expect("should generate node id");

        routing_table
            .network_manager()
            .address_filter()
            .punish_node_id(
                node_id.clone(),
                PunishmentReason::FailedToDecryptEnvelopeBody,
            );
        assert!(
            routing_table
                .lookup_node_id(node_id)
                .expect("should look up")
                .is_none(),
            "punished before any entry exists"
        );

        let nr = register_node(
            &routing_table,
            RoutingDomain::PublicInternet,
            &keys,
            vec![DialInfo::udp(public_address(1))],
            vec![],
        );
        assert_eq!(nr.state(Timestamp::now()), BucketEntryState::Punished);
    }
    mock_registry::terminate(registry).await;
}
