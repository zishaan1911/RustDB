//! Transaction ids, statuses and snapshots.

use std::collections::HashSet;

/// Transaction id. 0 is never assigned (it means "none" in a tuple's xmax).
pub type TxnId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnStatus {
    Active,
    Committed,
    /// Explicitly aborted, or never committed before a crash.
    Aborted,
}

/// What a transaction can see, fixed when it begins.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The transaction this snapshot belongs to.
    pub txn: TxnId,
    /// Ids `>= xmax` had not started when the snapshot was taken.
    pub xmax: TxnId,
    /// Other transactions active when the snapshot was taken.
    pub active: HashSet<TxnId>,
}

#[derive(Debug)]
pub struct TxnManager {
    next: TxnId,
    active: HashSet<TxnId>,
    /// Ids that ended without committing. Everything else below `next` that is not active
    /// committed (read-only transactions count as committed: they own no tuples).
    /// shortcut: aborted ids are kept until a vacuum removes their tuples; none exists yet.
    aborted: HashSet<TxnId>,
}

impl TxnManager {
    /// Fresh database: the first transaction gets id 1.
    pub fn new() -> TxnManager {
        TxnManager::from_checkpoint(1, HashSet::new())
    }

    /// Resume from saved state: `next` is the first unassigned id, `aborted` the ids that never
    /// committed. Nothing is active.
    pub fn from_checkpoint(next: TxnId, aborted: HashSet<TxnId>) -> TxnManager {
        TxnManager { next: next.max(1), active: HashSet::new(), aborted }
    }

    /// Start a transaction and take its snapshot.
    pub fn begin(&mut self) -> Snapshot {
        let txn = self.next;
        self.next += 1;
        let snap = Snapshot { txn, xmax: self.next, active: self.active.clone() };
        self.active.insert(txn);
        snap
    }

    pub fn commit(&mut self, txn: TxnId) {
        self.active.remove(&txn);
    }

    pub fn abort(&mut self, txn: TxnId) {
        self.active.remove(&txn);
        self.aborted.insert(txn);
    }

    pub fn status(&self, txn: TxnId) -> TxnStatus {
        if self.active.contains(&txn) {
            TxnStatus::Active
        } else if self.aborted.contains(&txn) || txn >= self.next {
            TxnStatus::Aborted
        } else {
            TxnStatus::Committed
        }
    }

    pub fn next_id(&self) -> TxnId {
        self.next
    }

    pub fn aborted(&self) -> &HashSet<TxnId> {
        &self.aborted
    }

    pub fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// After a vacuum has removed every tuple an aborted transaction wrote (and cleared every
    /// xmax it set), its id no longer needs remembering.
    pub fn clear_aborted(&mut self) {
        self.aborted.clear();
    }
}

impl Default for TxnManager {
    fn default() -> Self {
        TxnManager::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_assigns_ids_and_snapshots() {
        let mut m = TxnManager::new();
        let a = m.begin();
        let b = m.begin();
        assert_eq!((a.txn, a.xmax), (1, 2));
        assert_eq!((b.txn, b.xmax), (2, 3));
        assert!(a.active.is_empty());
        assert!(b.active.contains(&1) && !b.active.contains(&2));
    }

    #[test]
    fn status_transitions() {
        let mut m = TxnManager::new();
        let a = m.begin();
        let b = m.begin();
        assert_eq!(m.status(a.txn), TxnStatus::Active);
        m.commit(a.txn);
        m.abort(b.txn);
        assert_eq!(m.status(a.txn), TxnStatus::Committed);
        assert_eq!(m.status(b.txn), TxnStatus::Aborted);
        assert_eq!(m.status(99), TxnStatus::Aborted);
    }

    #[test]
    fn from_checkpoint_continues_ids_and_keeps_aborted() {
        let mut m = TxnManager::from_checkpoint(8, [3].into_iter().collect());
        assert_eq!(m.status(3), TxnStatus::Aborted);
        assert_eq!(m.status(4), TxnStatus::Committed);
        assert_eq!(m.begin().txn, 8);
        assert!(m.has_active());
        assert_eq!(TxnManager::from_checkpoint(0, HashSet::new()).next_id(), 1);
    }
}
