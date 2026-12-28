//! Tests that record store changes still reach disk when a commit is dropped or still running

use super::*;
use crate::tests::*;

fn random_key(vcrypto: &CryptoSystemGuard<'_>) -> OpaqueRecordKey {
    OpaqueRecordKey::new(
        vcrypto.kind(),
        BareOpaqueRecordKey::new(&vcrypto.random_bytes(vcrypto.hash_digest_length())),
    )
}

/// A record descriptor with one subkey. The record store doesn't check its signature.
fn descriptor(vcrypto: &CryptoSystemGuard<'_>, owner: PublicKey) -> SignedValueDescriptor {
    let schema_data: Bytes = DHTSchema::dflt(1).expect("schema").compile().into();
    SignedValueDescriptor::new(
        owner,
        schema_data,
        Signature::new(
            vcrypto.kind(),
            BareSignature::new(&vcrypto.random_bytes(vcrypto.signature_length())),
        ),
    )
}

fn new_record(vcrypto: &CryptoSystemGuard<'_>) -> Record<RemoteRecordDetail> {
    let owner = vcrypto.generate_keypair();
    Record::try_new(
        Timestamp::now(),
        Arc::new(descriptor(vcrypto, owner.key())),
        RemoteRecordDetail {},
    )
    .expect("should make record")
}

/// A value written by `writer`. The record store doesn't check its signature.
fn signed_value(vcrypto: &CryptoSystemGuard<'_>, writer: &KeyPair) -> Arc<SignedValueData> {
    Arc::new(SignedValueData::new(
        EncryptedValueData::try_new(
            ValueSeqNum::from(1),
            Bytes::from_static(b"inbound"),
            writer.key(),
            Some(vcrypto.random_nonce()),
        )
        .expect("should make value data"),
        Signature::new(
            vcrypto.kind(),
            BareSignature::new(&vcrypto.random_bytes(vcrypto.signature_length())),
        ),
    ))
}

/// Open the named store and load what is already in its tables
async fn open_store(
    registry: &VeilidComponentRegistry,
    name: &str,
) -> RecordStore<RemoteRecordDetail> {
    let limits = StorageManager::remote_limits_from_config(registry.config());
    RecordStore::try_new(&registry.table_store(), name, limits, None)
        .await
        .expect("should open record store")
}

fn assert_success(what: &str, result: VeilidAPIResult<InboundTransactCommandResult>) {
    assert!(
        matches!(result, Ok(InboundTransactCommandResult::Success(_))),
        "{what} failed: {result:?}"
    );
}

/// An inbound transaction creates a record when the uncommitted queue has room for only one
/// more change. Every change must still reach disk at the next flush.
pub async fn test_inbound_transaction_new_record_commits() {
    let name = "commit_action_inbound";
    let registry = mock_registry::init(name).await;
    let crypto = registry.crypto();
    let vcrypto = crypto.get(CRYPTO_KIND_VLD0).expect("vld0 cryptosystem");
    let store = open_store(&registry, name).await;

    let mut keys = vec![];
    for _ in 1..UNCOMMITTED_RECORDS_LIMIT {
        let key = random_key(&vcrypto);
        store
            .try_new_record(key.clone(), new_record(&vcrypto))
            .await
            .expect("should create record");
        keys.push(key);
    }

    // The owner writes subkey 0 of a record this node does not hold yet
    let owner = vcrypto.generate_keypair();
    let key = random_key(&vcrypto);
    let member_id = registry
        .storage_manager()
        .generate_member_id(&owner.key())
        .expect("member id");
    let InboundTransactBeginResult::Success(begin) = store
        .begin_inbound_transaction(
            &key,
            Some(descriptor(&vcrypto, owner.key())),
            false,
            member_id,
        )
        .await
        .expect("begin should not error")
    else {
        panic!("begin refused");
    };
    let transaction_id = begin.transaction_id;
    assert_success(
        "set",
        store
            .inbound_transaction_set(&key, transaction_id, 0, signed_value(&vcrypto, &owner))
            .await,
    );
    assert_success(
        "end",
        store.end_inbound_transaction(&key, transaction_id).await,
    );
    assert_success(
        "commit",
        store
            .commit_inbound_transaction(&key, transaction_id, || RemoteRecordDetail {})
            .await,
    );
    keys.push(key.clone());

    let late_key = random_key(&vcrypto);
    store
        .try_new_record(late_key.clone(), new_record(&vcrypto))
        .await
        .expect("should create record after the transaction");
    keys.push(late_key);
    store.flush().await.expect("should flush");

    let reopened = open_store(&registry, name).await;
    for (n, key) in keys.iter().enumerate() {
        assert!(
            reopened.contains_record(key),
            "record {} of {} should be on disk after the flush",
            n + 1,
            keys.len()
        );
    }
    let stored = reopened
        .get_subkey(&key, 0, false)
        .await
        .expect("get_subkey should not error")
        .and_then(|result| result.opt_value)
        .expect("the transaction's value should be on disk");
    assert_eq!(stored.value_data().seq(), ValueSeqNum::from(1));

    drop(reopened);
    drop(store);
    mock_registry::terminate(registry).await;
}

/// Hold the record table's only connection for half a second, then poll a flush once and drop
/// it. Its commit stays blocked until the returned hold ends.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn start_held_commit(
    store: &RecordStore<RemoteRecordDetail>,
) -> MustJoinHandle<Result<(), String>> {
    use core::pin::pin;
    use futures_util::poll;

    let database = store.unlocked_inner.record_table.database();
    let (held_sender, held_receiver) = flume::bounded(1);
    let hold = spawn("hold record table", async move {
        database
            .conn_mut(move |_| {
                let _ = held_sender.send(());
                std::thread::sleep(std::time::Duration::from_millis(500));
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    });
    held_receiver
        .recv_async()
        .await
        .expect("the hold should start");
    let mut flush = pin!(store.flush());
    assert!(
        poll!(flush.as_mut()).is_pending(),
        "the flush should wait for the held connection"
    );
    hold
}

/// Open a new copy of the store and return which of `keys` it finds on disk
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn on_disk<const N: usize>(
    registry: &VeilidComponentRegistry,
    name: &str,
    keys: [&OpaqueRecordKey; N],
) -> [bool; N] {
    let reopened = open_store(registry, name).await;
    keys.map(|key| reopened.contains_record(key))
}

/// A flush that is dropped while its table write waits still reaches disk, and later flushes
/// keep committing
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub async fn test_dropped_flush_still_commits() {
    let name = "commit_action_dropped";
    let registry = mock_registry::init(name).await;
    let crypto = registry.crypto();
    let vcrypto = crypto.get(CRYPTO_KIND_VLD0).expect("vld0 cryptosystem");
    let store = open_store(&registry, name).await;

    let first_key = random_key(&vcrypto);
    store
        .try_new_record(first_key.clone(), new_record(&vcrypto))
        .await
        .expect("should create record");
    let hold = start_held_commit(&store).await;
    hold.await.expect("the hold should end");

    let second_key = random_key(&vcrypto);
    store
        .try_new_record(second_key.clone(), new_record(&vcrypto))
        .await
        .expect("should create record after the dropped flush");

    // One flush is enough even if the dropped flush is still finishing
    timeout(5_000, store.flush())
        .await
        .expect("the flush should not wedge")
        .expect("should flush");
    let found = on_disk(&registry, name, [&first_key, &second_key]).await;
    assert_eq!(
        found,
        [true, true],
        "a later flush should put both records on disk"
    );

    drop(store);
    mock_registry::terminate(registry).await;
}

/// A flush that starts while another commit is running waits for it, then writes the newer
/// changes too
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub async fn test_flush_waits_for_commit_in_flight() {
    let name = "commit_action_in_flight";
    let registry = mock_registry::init(name).await;
    let crypto = registry.crypto();
    let vcrypto = crypto.get(CRYPTO_KIND_VLD0).expect("vld0 cryptosystem");
    let store = open_store(&registry, name).await;

    let first_key = random_key(&vcrypto);
    store
        .try_new_record(first_key.clone(), new_record(&vcrypto))
        .await
        .expect("should create record");
    let hold = start_held_commit(&store).await;

    let second_key = random_key(&vcrypto);
    store
        .try_new_record(second_key.clone(), new_record(&vcrypto))
        .await
        .expect("should create record while the first commit waits");
    timeout(5_000, store.flush())
        .await
        .expect("the flush should not wedge")
        .expect("should flush");
    hold.await.expect("the hold should end");

    let found = on_disk(&registry, name, [&first_key, &second_key]).await;
    assert_eq!(
        found,
        [true, true],
        "one flush should put the first record and the one made during its commit on disk"
    );

    drop(store);
    mock_registry::terminate(registry).await;
}

pub async fn test_all() {
    test_inbound_transaction_new_record_commits().await;
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    test_dropped_flush_still_commits().await;
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    test_flush_waits_for_commit_in_flight().await;
}
