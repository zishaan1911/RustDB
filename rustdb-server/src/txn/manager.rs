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
    committed: HashSet<TxnId>,
}

impl TxnManager {
    /// Fresh database: the first transaction gets id 1.
    pub fn new() -> TxnManager {
        todo!()
    }

    /// After crash recovery: `max_seen` is the largest id found in the WAL (0 if none),
    /// `committed` the ids with a Commit record. Nothing is active.
    /// shortcut: committed ids are kept in memory forever; add freezing/vacuum when this grows.
    pub fn recover(max_seen: TxnId, committed: HashSet<TxnId>) -> TxnManager {
        todo!()
    }

    /// Start a transaction and take its snapshot.
    pub fn begin(&mut self) -> Snapshot {
        todo!()
    }

    pub fn commit(&mut self, txn: TxnId) {
        todo!()
    }

    pub fn abort(&mut self, txn: TxnId) {
        todo!()
    }

    /// Committed if committed; Active if active; otherwise Aborted.
    pub fn status(&self, txn: TxnId) -> TxnStatus {
        todo!()
    }
}

impl Default for TxnManager {
    fn default() -> Self {
        TxnManager::new()
    }
}
