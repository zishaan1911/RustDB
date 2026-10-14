/// Record identifier: where a tuple lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Rid {
    pub page_id: u32,
    pub slot_id: u16,
}
