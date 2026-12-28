//! An End that a concurrent commit overtook is refused with the newer value as proof,
//! and the client counts that proof only for a value newer than any it read or wrote.

use super::test_inbound_transaction_set_validation::{assert_committed, Fixture};
use super::*;
use crate::storage_manager::outbound_transaction_manager::end_conflict_proven;

pub async fn test_end_after_concurrent_commit_returns_conflict() {
    info!("--- test_end_after_concurrent_commit_returns_conflict ---");
    let f = Fixture::startup().await;

    let xid_a = f.begin(&f.owner).await;

    // Another client commits subkey 0 while A's transaction is open
    let b_value = f.signed_value(&f.owner, 1, b"b").await;
    assert_committed(&f.transact_set(&f.owner, b_value.clone()).await);

    let a_value = f.signed_value(&f.owner, 1, b"a").await;
    assert!(matches!(
        f.command(xid_a, TransactCommand::Set, Some(0), Some(a_value))
            .await,
        NetworkResult::Value(InboundTransactCommandResult::Success(_))
    ));
    match f.command(xid_a, TransactCommand::End, None, None).await {
        NetworkResult::Value(InboundTransactCommandResult::EndConflict(c)) => {
            assert_eq!(c.subkey, 0);
            assert_eq!(c.value, b_value);
        }
        other => panic!(
            "end over a concurrent commit was not a conflict: {:?}",
            other
        ),
    }

    f.shutdown().await;
}

pub fn test_end_conflict_proven() {
    info!("--- test_end_conflict_proven ---");
    let seq = ValueSeqNum::from;

    assert!(end_conflict_proven(seq(4), seq(3), seq(3), false));
    // Newer than begin, but this transaction already read it
    assert!(!end_conflict_proven(seq(4), seq(3), seq(4), false));
    // Not newer than begin: a replayed value
    assert!(!end_conflict_proven(
        seq(3),
        seq(3),
        ValueSeqNum::NONE,
        false
    ));
    // This transaction's own write handed back
    assert!(!end_conflict_proven(seq(4), seq(3), seq(3), true));
    // Any written value is newer than an empty subkey
    assert!(end_conflict_proven(
        seq(0),
        ValueSeqNum::NONE,
        ValueSeqNum::NONE,
        false
    ));
}

pub async fn test_all() {
    test_end_after_concurrent_commit_returns_conflict().await;
    test_end_conflict_proven();
}
