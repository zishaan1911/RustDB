//! Snapshot-isolation rules over a tuple's (xmin, xmax).

use crate::error::DbResult;
use crate::storage::heap::TupleHeader;
use crate::txn::manager::{Snapshot, TxnId, TxnManager};

/// Did `txn`'s effects land before `snap` was taken? True for the snapshot's own txn;
/// otherwise the txn must be committed, `< snap.xmax`, and not in `snap.active`.
pub fn sees(txn: TxnId, snap: &Snapshot, mgr: &TxnManager) -> bool {
    todo!()
}

/// Visible if the inserter is seen, and the tuple is not deleted (xmax 0) or its deleter is not seen.
pub fn is_visible(h: &TupleHeader, snap: &Snapshot, mgr: &TxnManager) -> bool {
    todo!()
}

/// May `snap.txn` delete this (visible) tuple? Ok if xmax is 0 or its deleter aborted.
/// Otherwise another transaction deleted it concurrently (active, or committed after the
/// snapshot): `DbError::WriteConflict`. First updater wins.
pub fn check_delete(h: &TupleHeader, snap: &Snapshot, mgr: &TxnManager) -> DbResult<()> {
    todo!()
}
