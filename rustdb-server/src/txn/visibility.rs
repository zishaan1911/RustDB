//! Snapshot-isolation rules over a tuple's (xmin, xmax).

use crate::error::{DbError, DbResult};
use crate::storage::heap::TupleHeader;
use crate::txn::manager::{Snapshot, TxnId, TxnManager, TxnStatus};

/// Did `txn`'s effects land before `snap` was taken? True for the snapshot's own txn;
/// otherwise the txn must be committed, `< snap.xmax`, and not in `snap.active`.
pub fn sees(txn: TxnId, snap: &Snapshot, mgr: &TxnManager) -> bool {
    txn == snap.txn
        || (mgr.status(txn) == TxnStatus::Committed
            && txn < snap.xmax
            && !snap.active.contains(&txn))
}

/// Visible if the inserter is seen, and the tuple is not deleted (xmax 0) or its deleter is not seen.
pub fn is_visible(h: &TupleHeader, snap: &Snapshot, mgr: &TxnManager) -> bool {
    sees(h.xmin, snap, mgr) && (h.xmax == 0 || !sees(h.xmax, snap, mgr))
}

/// May `snap.txn` delete this (visible) tuple? Ok if xmax is 0 or its deleter aborted.
/// Otherwise another transaction deleted it concurrently (active, or committed after the
/// snapshot): `DbError::WriteConflict`. First updater wins.
pub fn check_delete(h: &TupleHeader, snap: &Snapshot, mgr: &TxnManager) -> DbResult<()> {
    // Already deleted by us: the caller will not see the tuple anyway.
    if h.xmax == 0 || h.xmax == snap.txn || mgr.status(h.xmax) == TxnStatus::Aborted {
        return Ok(());
    }
    Err(DbError::WriteConflict(format!(
        "tuple already deleted by transaction {}",
        h.xmax
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr(xmin: u64, xmax: u64) -> TupleHeader {
        TupleHeader { xmin, xmax }
    }

    #[test]
    fn own_insert_visible() {
        let mut m = TxnManager::new();
        let s = m.begin();
        assert!(is_visible(&hdr(s.txn, 0), &s, &m));
    }

    #[test]
    fn uncommitted_other_invisible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        let b = m.begin();
        assert!(!is_visible(&hdr(a.txn, 0), &b, &m));
    }

    #[test]
    fn committed_before_snapshot_visible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        m.commit(a.txn);
        let b = m.begin();
        assert!(is_visible(&hdr(a.txn, 0), &b, &m));
    }

    #[test]
    fn committed_after_snapshot_invisible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        let b = m.begin();
        m.commit(a.txn); // a was active in b's snapshot
        assert!(!is_visible(&hdr(a.txn, 0), &b, &m));
        let c = m.begin();
        m.commit(c.txn); // c started after b's snapshot
        assert!(!is_visible(&hdr(c.txn, 0), &b, &m));
    }

    #[test]
    fn aborted_inserter_invisible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        m.abort(a.txn);
        let b = m.begin();
        assert!(!is_visible(&hdr(a.txn, 0), &b, &m));
    }

    #[test]
    fn deleted_by_committed_before_snapshot_invisible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        m.commit(a.txn);
        let d = m.begin();
        m.commit(d.txn);
        let r = m.begin();
        assert!(!is_visible(&hdr(a.txn, d.txn), &r, &m));
    }

    #[test]
    fn deleted_by_active_or_later_still_visible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        m.commit(a.txn);
        let d = m.begin(); // active
        let r = m.begin();
        assert!(is_visible(&hdr(a.txn, d.txn), &r, &m));
        let later = m.begin();
        m.commit(later.txn);
        assert!(is_visible(&hdr(a.txn, later.txn), &r, &m));
    }

    #[test]
    fn deleted_by_aborted_visible() {
        let mut m = TxnManager::new();
        let a = m.begin();
        m.commit(a.txn);
        let d = m.begin();
        m.abort(d.txn);
        let r = m.begin();
        assert!(is_visible(&hdr(a.txn, d.txn), &r, &m));
    }

    #[test]
    fn own_delete_invisible() {
        let mut m = TxnManager::new();
        let s = m.begin();
        assert!(!is_visible(&hdr(s.txn, s.txn), &s, &m));
    }

    #[test]
    fn check_delete_ok_cases() {
        let mut m = TxnManager::new();
        let d = m.begin();
        m.abort(d.txn);
        let s = m.begin();
        assert!(check_delete(&hdr(1, 0), &s, &m).is_ok());
        assert!(check_delete(&hdr(1, d.txn), &s, &m).is_ok());
        assert!(check_delete(&hdr(1, s.txn), &s, &m).is_ok());
    }

    #[test]
    fn check_delete_conflicts() {
        let mut m = TxnManager::new();
        let active = m.begin();
        let s = m.begin();
        assert!(matches!(
            check_delete(&hdr(1, active.txn), &s, &m),
            Err(DbError::WriteConflict(_))
        ));
        m.commit(active.txn); // committed after s's snapshot
        assert!(matches!(
            check_delete(&hdr(1, active.txn), &s, &m),
            Err(DbError::WriteConflict(_))
        ));
    }

    #[test]
    fn checkpoint_state_keeps_aborted_and_continues_ids() {
        let m = TxnManager::from_checkpoint(6, [1, 3, 5].into_iter().collect());
        assert_eq!(m.status(2), TxnStatus::Committed);
        assert_eq!(m.status(3), TxnStatus::Aborted);
        let mut m = m;
        let s = m.begin();
        assert_eq!(s.txn, 6);
        assert!(is_visible(&hdr(4, 0), &s, &m));
        assert!(!is_visible(&hdr(3, 0), &s, &m));
    }
}
