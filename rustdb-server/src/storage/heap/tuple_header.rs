//! Fixed MVCC header stored at the start of every tuple's bytes.
//!
//! Layout (little-endian): `[0..8] xmin u64` `[8..16] xmax u64`. Then the encoded row.
//! `xmin` is the inserting transaction. `xmax` is the deleting transaction, 0 if none.

pub const TUPLE_HEADER_SIZE: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TupleHeader {
    pub xmin: u64,
    pub xmax: u64,
}

impl TupleHeader {
    /// Read the header from the first 16 bytes of `tuple`. Panics if shorter (callers only
    /// pass tuples produced by `HeapFile`, which always carry a header).
    pub fn read(tuple: &[u8]) -> TupleHeader {
        TupleHeader {
            xmin: u64::from_le_bytes(tuple[0..8].try_into().unwrap()),
            xmax: u64::from_le_bytes(tuple[8..16].try_into().unwrap()),
        }
    }

    /// Write the header into the first 16 bytes of `tuple`.
    pub fn write(&self, tuple: &mut [u8]) {
        tuple[0..8].copy_from_slice(&self.xmin.to_le_bytes());
        tuple[8..16].copy_from_slice(&self.xmax.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let h = TupleHeader { xmin: 7, xmax: u64::MAX };
        let mut buf = [0u8; 20];
        h.write(&mut buf);
        assert_eq!(TupleHeader::read(&buf), h);
        assert_eq!(&buf[16..], &[0; 4]);
    }
}
