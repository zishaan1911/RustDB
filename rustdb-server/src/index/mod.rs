//! In-memory ordered secondary index; the engine rebuilds it from the heap at startup.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Bound;

use crate::executor::value::Value;
use crate::storage::heap::Rid;

/// A non-NULL value with a total order: Int and Float compare numerically (Float by
/// `total_cmp`), Text lexicographically, Bool false < true; different kinds by `rank`.
#[derive(Debug, Clone)]
struct Key(Value);

impl Key {
    /// `None` for NULL.
    fn new(v: &Value) -> Option<Key> {
        (*v != Value::Null).then(|| Key(v.clone()))
    }

    fn rank(&self) -> u8 {
        match self.0 {
            Value::Int(_) | Value::Float(_) => 0,
            Value::Text(_) => 1,
            _ => 2,
        }
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Key) -> Ordering {
        match (&self.0, &other.0) {
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            // shortcut: Int vs Float goes through f64, imprecise above 2^53.
            (Value::Int(a), Value::Float(b)) => (*a as f64).total_cmp(b),
            (Value::Float(a), Value::Int(b)) => a.total_cmp(&(*b as f64)),
            (Value::Float(a), Value::Float(b)) => a.total_cmp(b),
            (Value::Text(a), Value::Text(b)) => a.cmp(b),
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Key) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

#[derive(Debug, Default)]
pub struct OrderedIndex {
    map: BTreeMap<Key, Vec<Rid>>,
    entries: usize,
}

impl OrderedIndex {
    pub fn new() -> Self {
        OrderedIndex::default()
    }

    /// NULL keys are not indexed (ignored).
    pub fn insert(&mut self, key: &Value, rid: Rid) {
        let Some(k) = Key::new(key) else { return };
        self.map.entry(k).or_default().push(rid);
        self.entries += 1;
    }

    pub fn remove(&mut self, key: &Value, rid: Rid) {
        let Some(k) = Key::new(key) else { return };
        let Some(rids) = self.map.get_mut(&k) else { return };
        let Some(pos) = rids.iter().position(|r| *r == rid) else { return };
        rids.remove(pos);
        self.entries -= 1;
        if rids.is_empty() {
            self.map.remove(&k);
        }
    }

    /// Rids whose key lies within the bounds, in key order (rids of one key in insertion order).
    pub fn range(&self, lo: Bound<&Value>, hi: Bound<&Value>) -> Vec<Rid> {
        let (Some(lo), Some(hi)) = (convert(lo), convert(hi)) else { return Vec::new() };
        // BTreeMap::range panics on inverted or empty-excluded ranges; those are just empty.
        if let (Some(a), Some(b)) = (bound_key(&lo), bound_key(&hi)) {
            match a.cmp(b) {
                Ordering::Greater => return Vec::new(),
                Ordering::Equal if matches!(lo, Bound::Excluded(_)) || matches!(hi, Bound::Excluded(_)) => {
                    return Vec::new()
                }
                _ => {}
            }
        }
        self.map.range((lo, hi)).flat_map(|(_, rids)| rids.iter().copied()).collect()
    }

    /// Number of (key, rid) entries.
    pub fn len(&self) -> usize {
        self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }
}

/// `None` if the bound's value is NULL (the range is then empty).
fn convert(b: Bound<&Value>) -> Option<Bound<Key>> {
    Some(match b {
        Bound::Unbounded => Bound::Unbounded,
        Bound::Included(v) => Bound::Included(Key::new(v)?),
        Bound::Excluded(v) => Bound::Excluded(Key::new(v)?),
    })
}

fn bound_key(b: &Bound<Key>) -> Option<&Key> {
    match b {
        Bound::Included(k) | Bound::Excluded(k) => Some(k),
        Bound::Unbounded => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rid(n: u16) -> Rid {
        Rid { page_id: 0, slot_id: n }
    }

    fn i(v: i64) -> Value {
        Value::Int(v)
    }

    fn index() -> OrderedIndex {
        let mut ix = OrderedIndex::new();
        for (k, r) in [(3, 3), (1, 1), (2, 2), (5, 5), (4, 4)] {
            ix.insert(&i(k), rid(r));
        }
        ix
    }

    fn slots(rids: Vec<Rid>) -> Vec<u16> {
        rids.into_iter().map(|r| r.slot_id).collect()
    }

    #[test]
    fn all_bound_combinations() {
        use Bound::*;
        let ix = index();
        let (two, four) = (i(2), i(4));
        assert_eq!(slots(ix.range(Unbounded, Unbounded)), vec![1, 2, 3, 4, 5]);
        assert_eq!(slots(ix.range(Included(&two), Included(&four))), vec![2, 3, 4]);
        assert_eq!(slots(ix.range(Excluded(&two), Included(&four))), vec![3, 4]);
        assert_eq!(slots(ix.range(Included(&two), Excluded(&four))), vec![2, 3]);
        assert_eq!(slots(ix.range(Excluded(&two), Excluded(&four))), vec![3]);
        assert_eq!(slots(ix.range(Unbounded, Excluded(&two))), vec![1]);
        assert_eq!(slots(ix.range(Included(&four), Unbounded)), vec![4, 5]);
        assert_eq!(slots(ix.range(Excluded(&four), Unbounded)), vec![5]);
    }

    #[test]
    fn inverted_and_empty_ranges_do_not_panic() {
        use Bound::*;
        let ix = index();
        let (two, four) = (i(2), i(4));
        assert!(ix.range(Included(&four), Included(&two)).is_empty());
        assert!(ix.range(Excluded(&two), Excluded(&two)).is_empty());
        assert!(ix.range(Included(&two), Excluded(&two)).is_empty());
        assert_eq!(slots(ix.range(Included(&two), Included(&two))), vec![2]);
    }

    #[test]
    fn null_ignored_and_null_bound_is_empty() {
        use Bound::*;
        let mut ix = index();
        ix.insert(&Value::Null, rid(9));
        assert_eq!(ix.len(), 5);
        ix.remove(&Value::Null, rid(9));
        assert_eq!(ix.len(), 5);
        assert!(ix.range(Included(&Value::Null), Unbounded).is_empty());
        assert!(ix.range(Unbounded, Excluded(&Value::Null)).is_empty());
    }

    #[test]
    fn int_and_float_are_the_same_key() {
        use Bound::*;
        let mut ix = OrderedIndex::new();
        ix.insert(&i(2), rid(1));
        ix.insert(&Value::Float(2.0), rid(2));
        ix.insert(&Value::Float(2.5), rid(3));
        let two = Value::Float(2.0);
        assert_eq!(slots(ix.range(Included(&two), Included(&two))), vec![1, 2]);
        assert_eq!(slots(ix.range(Excluded(&i(2)), Unbounded)), vec![3]);
    }

    #[test]
    fn duplicates_keep_insertion_order_and_remove_one() {
        use Bound::*;
        let mut ix = OrderedIndex::new();
        let k = i(7);
        for r in [3, 1, 2] {
            ix.insert(&k, rid(r));
        }
        assert_eq!(ix.len(), 3);
        assert_eq!(slots(ix.range(Included(&k), Included(&k))), vec![3, 1, 2]);
        ix.remove(&k, rid(1));
        ix.remove(&k, rid(1)); // already gone: no-op
        ix.remove(&i(8), rid(2)); // unknown key: no-op
        assert_eq!(ix.len(), 2);
        assert_eq!(slots(ix.range(Unbounded, Unbounded)), vec![3, 2]);
        ix.remove(&k, rid(3));
        ix.remove(&k, rid(2));
        assert!(ix.is_empty());
        assert!(ix.range(Unbounded, Unbounded).is_empty());
    }

    #[test]
    fn text_bool_and_mixed_kinds() {
        use Bound::*;
        let mut ix = OrderedIndex::new();
        ix.insert(&Value::Text("b".into()), rid(1));
        ix.insert(&Value::Text("a".into()), rid(2));
        ix.insert(&Value::Bool(true), rid(3));
        ix.insert(&Value::Bool(false), rid(4));
        ix.insert(&i(1), rid(5));
        // numbers < text < bool
        assert_eq!(slots(ix.range(Unbounded, Unbounded)), vec![5, 2, 1, 4, 3]);
        let a = Value::Text("a".into());
        assert_eq!(slots(ix.range(Excluded(&a), Unbounded)), vec![1, 4, 3]);
    }
}
