//! Tests that closing records and shutdown don't hang when a record store commit never finishes

use super::*;
use crate::tests::*;

/// Start a mock node whose local store holds a new record with a commit that never finishes
async fn init_with_lost_commit(name: &str) -> (VeilidComponentRegistry, RecordKey) {
    let registry = mock_registry::init(name).await;
    let record_key = {
        let crypto = registry.crypto();
        let vcrypto = crypto.get(CRYPTO_KIND_VLD0).expect("vld0 cryptosystem");
        let owner = vcrypto.generate_keypair();
        let schema_data: Bytes = DHTSchema::dflt(1).expect("schema").compile().into();
        let descriptor = SignedValueDescriptor::new(
            owner.key(),
            schema_data,
            Signature::new(
                vcrypto.kind(),
                BareSignature::new(&vcrypto.random_bytes(vcrypto.signature_length())),
            ),
        );
        let record = Record::<LocalRecordDetail>::try_new(
            Timestamp::now(),
            Arc::new(descriptor),
            LocalRecordDetail::new(SafetySelection::Unsafe(Sequencing::PreferOrdered)),
        )
        .expect("should make record");
        let key = OpaqueRecordKey::new(
            vcrypto.kind(),
            BareOpaqueRecordKey::new(&vcrypto.random_bytes(vcrypto.hash_digest_length())),
        );

        let store = registry
            .storage_manager()
            .get_local_record_store()
            .expect("local record store");
        store
            .try_new_record(key.clone(), record)
            .await
            .expect("should create record");
        assert!(
            store.forget_commit_action(),
            "the new record should need a commit"
        );
        RecordKey::from_opaque(key, None)
    };
    (registry, record_key)
}

/// Run a future on its own task and return its output if it finishes within five seconds. If
/// it hangs, only that task is stuck.
async fn finishes<T: Send + 'static>(
    name: &str,
    fut: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = flume::bounded(1);
    spawn_detached(name, async move {
        let _ = sender.send(fut.await);
    });
    timeout(5_000, receiver.recv_async()).await.ok()?.ok()
}

/// Whether shutdown finishes within five seconds
async fn shutdown_finishes(registry: VeilidComponentRegistry) -> bool {
    finishes("shutdown", mock_registry::terminate(registry))
        .await
        .is_some()
}

/// Shutdown gives up on the final flush of a record store whose commit never finishes
pub async fn test_shutdown_with_lost_commit() {
    info!("--- test_shutdown_with_lost_commit ---");
    let (registry, _) = init_with_lost_commit("shutdown_lost_commit").await;

    assert!(
        shutdown_finishes(registry).await,
        "shutdown should finish when a record store commit never does"
    );
}

/// Shutdown stops the flush task even while it waits on a commit that never finishes
pub async fn test_shutdown_with_lost_commit_in_flush_task() {
    info!("--- test_shutdown_with_lost_commit_in_flush_task ---");
    let (registry, _) = init_with_lost_commit("shutdown_lost_commit_flush_task").await;
    {
        let storage_manager = registry.storage_manager();
        storage_manager
            .flush_record_stores_task
            .tick()
            .await
            .expect("the flush task should start");
        sleep(200).await;
        assert!(
            storage_manager.flush_record_stores_task.is_running(),
            "the flush task should be waiting on the lost commit"
        );
    }

    assert!(
        shutdown_finishes(registry).await,
        "shutdown should finish when the flush task waits on a commit that never does"
    );
}

/// Closing a record gives up on its flush when a record store commit never finishes
pub async fn test_close_record_with_lost_commit() {
    info!("--- test_close_record_with_lost_commit ---");
    let (registry, record_key) = init_with_lost_commit("close_record_lost_commit").await;

    let close_registry = registry.clone();
    let res = finishes("close_record", async move {
        close_registry
            .storage_manager()
            .close_record(record_key)
            .await
    })
    .await;
    assert!(
        matches!(res, Some(Ok(()))),
        "close_record should return Ok within five seconds when a record store commit never finishes, got {:?}",
        res
    );

    assert!(
        shutdown_finishes(registry).await,
        "shutdown should finish after close_record gives up on a commit that never does"
    );
}

/// Closing all records gives up on its flush when a record store commit never finishes
#[cfg(feature = "debug-api")]
pub async fn test_close_all_records_with_lost_commit() {
    info!("--- test_close_all_records_with_lost_commit ---");
    let (registry, _) = init_with_lost_commit("close_all_records_lost_commit").await;

    let close_registry = registry.clone();
    let res = finishes("close_all_records", async move {
        close_registry.storage_manager().close_all_records().await
    })
    .await;
    assert!(
        matches!(res, Some(Ok(()))),
        "close_all_records should return Ok within five seconds when a record store commit never finishes, got {:?}",
        res
    );

    assert!(
        shutdown_finishes(registry).await,
        "shutdown should finish after close_all_records gives up on a commit that never does"
    );
}

pub async fn test_all() {
    test_shutdown_with_lost_commit().await;
    test_shutdown_with_lost_commit_in_flush_task().await;
    test_close_record_with_lost_commit().await;
    #[cfg(feature = "debug-api")]
    test_close_all_records_with_lost_commit().await;
}
