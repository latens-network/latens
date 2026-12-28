use super::*;
use crate::storage_manager::{EncryptedValueData, SignedValueData, TransactEndConflict};
use crate::tests::*;

struct Fixture {
    api: VeilidAPI,
    owner: KeyPair,
    descriptor: Arc<SignedValueDescriptor>,
    opaque_record_key: OpaqueRecordKey,
}

impl Fixture {
    async fn startup() -> Self {
        let (update_callback, config) = fixture_veilid_core();
        let api = api_startup(update_callback, config)
            .await
            .expect("startup failed");
        let crypto = api.crypto().unwrap();
        let vcrypto = crypto.get(CRYPTO_KIND_VLD0).expect("vld0 cryptosystem");
        let owner = vcrypto.generate_keypair();
        let avcrypto = vcrypto.as_async();

        let schema_data: Bytes = DHTSchema::dflt(1).expect("schema").compile().into();
        let descriptor = SignedValueDescriptor::make_signature(
            owner.key(),
            schema_data.clone(),
            &avcrypto,
            owner.secret(),
        )
        .await
        .expect("descriptor");
        let opaque_record_key =
            make_opaque_record_key(&avcrypto, owner.key().ref_value(), &schema_data).await;

        Self {
            api,
            owner,
            descriptor: Arc::new(descriptor),
            opaque_record_key,
        }
    }

    fn value_data(&self, seq: u32) -> EncryptedValueData {
        let crypto = self.api.crypto().unwrap();
        let vcrypto = crypto.get(CRYPTO_KIND_VLD0).expect("vld0 cryptosystem");
        EncryptedValueData::try_new(
            ValueSeqNum::from(seq),
            Bytes::from_static(b"newer"),
            self.owner.key(),
            Some(vcrypto.random_nonce()),
        )
        .expect("value data")
    }

    async fn conflict(&self, seq: u32) -> TransactEndConflict {
        let crypto = self.api.crypto().unwrap();
        let avcrypto = crypto
            .get_async(CRYPTO_KIND_VLD0)
            .expect("vld0 cryptosystem");
        let value = SignedValueData::make_signature(
            self.value_data(seq),
            &self.owner.key(),
            0,
            &avcrypto,
            &self.owner.secret(),
        )
        .await
        .expect("signature");
        TransactEndConflict {
            subkey: 0,
            value: Arc::new(value),
        }
    }

    fn forged_conflict(&self, seq: u32) -> TransactEndConflict {
        let garbage_sig = Signature::new(CRYPTO_KIND_VLD0, BareSignature::new(&[0u8; 64]));
        TransactEndConflict {
            subkey: 0,
            value: Arc::new(SignedValueData::new(self.value_data(seq), garbage_sig)),
        }
    }

    async fn validate(
        &self,
        command: TransactCommand,
        answer: &RPCOperationTransactCommandA,
    ) -> Result<(), RPCError> {
        let question_context = QuestionContext::TransactCommand(ValidateTransactCommandContext {
            opaque_record_key: self.opaque_record_key.clone(),
            command,
            descriptor: self.descriptor.clone(),
            opt_subkey: None,
            opt_value: None,
        });
        let validate_context = RPCValidateContext {
            registry: self.api.core_context().unwrap().registry(),
            question_context: Some(&question_context),
        };
        answer.validate(&validate_context).await
    }

    fn decode(&self, buffer: &[u8]) -> Result<RPCOperationTransactCommandA, RPCError> {
        let decode_context = RPCDecodeContext {
            registry: self.api.core_context().unwrap().registry(),
            origin_routing_domain: RoutingDomain::PublicInternet,
        };
        let mut cursor = buffer;
        let message = capnp::serialize_packed::read_message(
            &mut cursor,
            capnp::message::ReaderOptions::new(),
        )
        .unwrap();
        let reader = message
            .get_root::<veilid_capnp::operation_transact_command_a::Reader>()
            .unwrap();
        RPCOperationTransactCommandA::decode(&decode_context, &reader)
    }
}

fn to_bytes(message_builder: capnp::message::Builder<capnp::message::HeapAllocator>) -> Vec<u8> {
    canonical_message_builder_to_bytes_writer_packed(message_builder, |size| {
        BytesWriter::with_capacity(size)
    })
    .unwrap()
    .into_inner()
    .to_vec()
}

fn encode(answer: &RPCOperationTransactCommandA) -> Vec<u8> {
    let mut message_builder = capnp::message::Builder::new_default();
    let mut builder =
        message_builder.init_root::<veilid_capnp::operation_transact_command_a::Builder>();
    answer.encode(&mut builder).unwrap();
    to_bytes(message_builder)
}

// The conflict survives the wire, and an answer without one decodes as before
pub async fn test_end_conflict_round_trip() {
    let f = Fixture::startup().await;
    let conflict = f.conflict(3).await;

    let answer = RPCOperationTransactCommandA::try_new(
        false,
        TimestampDuration::new(0),
        None,
        None,
        None,
        Some(conflict.clone()),
    )
    .unwrap();
    let decoded = f.decode(&encode(&answer)).unwrap();
    let (valid, _, _, _, _, opt_conflict) = decoded.destructure();
    assert!(!valid);
    let decoded_conflict = opt_conflict.expect("conflict was dropped");
    assert_eq!(decoded_conflict.subkey, conflict.subkey);
    assert_eq!(decoded_conflict.value, conflict.value);

    let plain = RPCOperationTransactCommandA::try_new(
        false,
        TimestampDuration::new(0),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (_, _, _, _, _, opt_conflict) = f.decode(&encode(&plain)).unwrap().destructure();
    assert!(opt_conflict.is_none());

    f.api.shutdown().await;
}

// A conflict rides only on a refused End, and only with its writer's signature
pub async fn test_end_conflict_rejected_unless_proven() {
    let f = Fixture::startup().await;
    let conflict = f.conflict(3).await;

    // On a valid answer it is a protocol error
    let mut message_builder = capnp::message::Builder::new_default();
    let mut builder =
        message_builder.init_root::<veilid_capnp::operation_transact_command_a::Builder>();
    builder.set_transaction_valid(true);
    builder.set_subkey(ValueSubkey::MAX);
    let mut ec_builder = builder.reborrow().init_end_conflict();
    ec_builder.set_subkey(conflict.subkey);
    encode_signed_value_data(&conflict.value, &mut ec_builder.init_value()).unwrap();
    assert!(matches!(
        f.decode(&to_bytes(message_builder)),
        Err(RPCError::Protocol(_))
    ));

    let answer = |c: TransactEndConflict| {
        RPCOperationTransactCommandA::try_new(
            false,
            TimestampDuration::new(0),
            None,
            None,
            None,
            Some(c),
        )
        .unwrap()
    };
    f.validate(TransactCommand::End, &answer(conflict.clone()))
        .await
        .expect("a signed conflict on End should validate");
    assert!(matches!(
        f.validate(TransactCommand::Commit, &answer(conflict.clone()))
            .await,
        Err(RPCError::Protocol(_))
    ));
    assert!(matches!(
        f.validate(TransactCommand::End, &answer(f.forged_conflict(3)))
            .await,
        Err(RPCError::Protocol(_))
    ));
    let out_of_schema = TransactEndConflict {
        subkey: 1,
        ..conflict
    };
    assert!(matches!(
        f.validate(TransactCommand::End, &answer(out_of_schema))
            .await,
        Err(RPCError::Protocol(_))
    ));

    f.api.shutdown().await;
}
