use crate::error::DbResult;
use crate::executor::operator::Operator;
use crate::executor::row::Row;

/// Skips the first `offset` rows, then yields at most `limit` (all if `None`). Stops pulling
/// from the child once the limit is reached.
pub struct Limit<'a> {
    child: Box<dyn Operator + 'a>,
    offset: u64,
    limit: Option<u64>,
}

impl<'a> Limit<'a> {
    pub fn new(child: Box<dyn Operator + 'a>, offset: u64, limit: Option<u64>) -> Limit<'a> {
        Limit { child, offset, limit }
    }
}

impl Operator for Limit<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        if self.limit == Some(0) {
            return Ok(None);
        }
        while self.offset > 0 {
            if self.child.next()?.is_none() {
                return Ok(None);
            }
            self.offset -= 1;
        }
        let row = self.child.next()?;
        if row.is_some() {
            if let Some(l) = self.limit.as_mut() {
                *l -= 1;
            }
        }
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::value::Value;

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn rows(n: i64) -> Box<dyn Operator> {
        let rows: Vec<Row> = (0..n).map(|i| Row { rid: None, header: None, values: vec![Value::Int(i)] }).collect();
        Box::new(Mock(rows.into_iter()))
    }

    fn collect(l: &mut Limit) -> Vec<i64> {
        let mut out = vec![];
        while let Some(r) = l.next().unwrap() {
            match r.values[0] {
                Value::Int(i) => out.push(i),
                _ => unreachable!(),
            }
        }
        out
    }

    #[test]
    fn no_limit_no_offset() {
        assert_eq!(collect(&mut Limit::new(rows(3), 0, None)), vec![0, 1, 2]);
    }

    #[test]
    fn limit_only() {
        assert_eq!(collect(&mut Limit::new(rows(5), 0, Some(2))), vec![0, 1]);
    }

    #[test]
    fn offset_and_limit() {
        assert_eq!(collect(&mut Limit::new(rows(5), 1, Some(2))), vec![1, 2]);
    }

    #[test]
    fn offset_only() {
        assert_eq!(collect(&mut Limit::new(rows(5), 3, None)), vec![3, 4]);
    }

    #[test]
    fn offset_past_end() {
        assert_eq!(collect(&mut Limit::new(rows(3), 10, None)), Vec::<i64>::new());
        assert_eq!(collect(&mut Limit::new(rows(3), 3, Some(1))), Vec::<i64>::new());
    }

    #[test]
    fn limit_zero() {
        assert_eq!(collect(&mut Limit::new(rows(3), 0, Some(0))), Vec::<i64>::new());
        assert_eq!(collect(&mut Limit::new(rows(3), 1, Some(0))), Vec::<i64>::new());
    }

    #[test]
    fn limit_larger_than_input() {
        assert_eq!(collect(&mut Limit::new(rows(2), 0, Some(10))), vec![0, 1]);
    }

    #[test]
    fn stops_pulling_after_limit() {
        struct Panicky(i64);
        impl Operator for Panicky {
            fn next(&mut self) -> DbResult<Option<Row>> {
                assert!(self.0 < 2, "pulled past the limit");
                self.0 += 1;
                Ok(Some(Row { rid: None, header: None, values: vec![Value::Int(self.0)] }))
            }
        }
        let mut l = Limit::new(Box::new(Panicky(0)), 0, Some(2));
        assert!(l.next().unwrap().is_some());
        assert!(l.next().unwrap().is_some());
        assert_eq!(l.next(), Ok(None));
        assert_eq!(l.next(), Ok(None));
    }
}
