//! SQL text -> `ast::Statement`s, via sqlparser-rs (GenericDialect).

use sqlparser::ast as sp;
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;

use crate::catalog::{Column, DataType};
use crate::error::{DbError, DbResult};
use crate::executor::value::Value;
use crate::sql::parser::ast::{AggFunc, BinaryOp, Expr, OrderBy, Select, SelectItem, Statement};

/// Parse one or more `;`-separated statements.
/// `DbError::Syntax` if sqlparser rejects the text or it is empty;
/// `DbError::Unsupported` for valid SQL outside the MVP subset.
pub fn parse(sql: &str) -> DbResult<Vec<Statement>> {
    let stmts = Parser::parse_sql(&GenericDialect {}, sql).map_err(|e| DbError::Syntax(e.to_string()))?;
    if stmts.is_empty() {
        return Err(DbError::Syntax("empty query".into()));
    }
    stmts.iter().map(lower_statement).collect()
}

fn unsupported<T>(what: &str) -> DbResult<T> {
    Err(DbError::Unsupported(what.into()))
}

fn ident(i: &sp::Ident) -> String {
    i.value.to_lowercase()
}

fn object_name(n: &sp::ObjectName) -> DbResult<String> {
    match n.0.as_slice() {
        [sp::ObjectNamePart::Identifier(i)] => Ok(ident(i)),
        _ => unsupported("qualified table or column name"),
    }
}

fn lower_statement(s: &sp::Statement) -> DbResult<Statement> {
    match s {
        sp::Statement::CreateTable(ct) => lower_create(ct),
        sp::Statement::Insert(i) => lower_insert(i),
        sp::Statement::Query(q) => lower_select(q),
        sp::Statement::Delete(d) => lower_delete(d),
        sp::Statement::Update(u) => lower_update(u),
        _ => unsupported("statement"),
    }
}

fn lower_create(ct: &sp::CreateTable) -> DbResult<Statement> {
    if ct.query.is_some() {
        return unsupported("CREATE TABLE ... AS SELECT");
    }
    if ct.or_replace || ct.temporary || ct.external || ct.like.is_some() || ct.clone.is_some() {
        return unsupported("CREATE TABLE modifier");
    }
    if !ct.constraints.is_empty() {
        return unsupported("table constraint");
    }
    if ct.columns.is_empty() {
        return Err(DbError::Syntax("table must have at least one column".into()));
    }
    let mut columns: Vec<Column> = Vec::new();
    for c in &ct.columns {
        let name = ident(&c.name);
        if columns.iter().any(|x| x.name == name) {
            return Err(DbError::Syntax(format!("duplicate column name: {name}")));
        }
        let data_type = lower_type(&c.data_type)?;
        let mut nullable = true;
        for o in &c.options {
            match &o.option {
                sp::ColumnOption::Null => {}
                sp::ColumnOption::NotNull | sp::ColumnOption::PrimaryKey(_) => nullable = false,
                _ => return unsupported("column option"),
            }
        }
        columns.push(Column { name, data_type, nullable });
    }
    Ok(Statement::CreateTable { name: object_name(&ct.name)?, columns, if_not_exists: ct.if_not_exists })
}

fn lower_type(t: &sp::DataType) -> DbResult<DataType> {
    use sp::DataType as T;
    match t {
        T::Int(_) | T::Integer(_) | T::BigInt(_) | T::SmallInt(_) | T::TinyInt(_) => Ok(DataType::Int),
        T::Text | T::Varchar(_) | T::Char(_) | T::Character(_) | T::String(_) | T::CharacterVarying(_) => {
            Ok(DataType::Text)
        }
        T::Boolean | T::Bool => Ok(DataType::Bool),
        _ => unsupported(&format!("column type {t}")),
    }
}

/// Rejects every query clause beyond the bare body (ORDER BY / LIMIT only when `order_limit`).
fn plain_body(q: &sp::Query, order_limit: bool) -> DbResult<&sp::SetExpr> {
    if q.with.is_some() {
        return unsupported("WITH");
    }
    if !order_limit && q.order_by.is_some() {
        return unsupported("ORDER BY");
    }
    if (!order_limit && q.limit_clause.is_some()) || q.fetch.is_some() {
        return unsupported("LIMIT/OFFSET");
    }
    if !q.locks.is_empty() || q.for_clause.is_some() || q.settings.is_some() || q.format_clause.is_some() {
        return unsupported("query clause");
    }
    if !q.pipe_operators.is_empty() {
        return unsupported("pipe operator");
    }
    Ok(&q.body)
}

fn lower_insert(i: &sp::Insert) -> DbResult<Statement> {
    if i.on.is_some() || i.returning.is_some() || i.or.is_some() || i.overwrite || i.ignore || i.replace_into {
        return unsupported("INSERT modifier");
    }
    let table = match &i.table {
        sp::TableObject::TableName(n) => object_name(n)?,
        _ => return unsupported("INSERT target"),
    };
    let columns = if i.columns.is_empty() {
        None
    } else {
        Some(i.columns.iter().map(object_name).collect::<DbResult<Vec<_>>>()?)
    };
    let Some(src) = &i.source else {
        return unsupported("INSERT without VALUES");
    };
    let sp::SetExpr::Values(v) = plain_body(src, false)? else {
        return unsupported("INSERT source other than VALUES");
    };
    let rows = v
        .rows
        .iter()
        .map(|r| r.content.iter().map(|e| lower_plain(e, "INSERT")).collect::<DbResult<Vec<_>>>())
        .collect::<DbResult<Vec<_>>>()?;
    Ok(Statement::Insert { table, columns, rows })
}

/// The single plain table of a FROM list, or an error for joins/subqueries/functions.
fn single_table(from: &[sp::TableWithJoins]) -> DbResult<String> {
    let [t] = from else {
        return unsupported("more than one table in FROM");
    };
    if !t.joins.is_empty() {
        return unsupported("JOIN");
    }
    match &t.relation {
        sp::TableFactor::Table { name, args: None, .. } => object_name(name),
        sp::TableFactor::Table { .. } => unsupported("table function"),
        _ => unsupported("subquery or derived table"),
    }
}

fn lower_select(q: &sp::Query) -> DbResult<Statement> {
    let sp::SetExpr::Select(s) = plain_body(q, true)? else {
        return unsupported("set operation or non-SELECT query");
    };
    if s.distinct.is_some() {
        return unsupported("DISTINCT");
    }
    if s.top.is_some() || s.into.is_some() || !s.lateral_views.is_empty() || s.prewhere.is_some() {
        return unsupported("SELECT clause");
    }
    let group_by = match &s.group_by {
        sp::GroupByExpr::Expressions(e, m) if m.is_empty() => {
            e.iter().map(|x| lower_plain(x, "GROUP BY")).collect::<DbResult<Vec<_>>>()?
        }
        _ => return unsupported("GROUP BY ALL or modifier"),
    };
    if s.having.is_some() {
        return unsupported("HAVING");
    }
    if s.qualify.is_some() || !s.cluster_by.is_empty() || !s.distribute_by.is_empty() || !s.sort_by.is_empty() {
        return unsupported("SELECT clause");
    }
    let from = if s.from.is_empty() { None } else { Some(single_table(&s.from)?) };
    let projection = s
        .projection
        .iter()
        .map(|item| match item {
            sp::SelectItem::UnnamedExpr(e) => Ok(SelectItem::Expr { expr: lower_expr(e)?, alias: None }),
            sp::SelectItem::ExprWithAlias { expr, alias } => {
                Ok(SelectItem::Expr { expr: lower_expr(expr)?, alias: Some(ident(alias)) })
            }
            sp::SelectItem::Wildcard(_) | sp::SelectItem::QualifiedWildcard(..) => Ok(SelectItem::Wildcard),
            _ => unsupported("select item"),
        })
        .collect::<DbResult<Vec<_>>>()?;
    let filter = s.selection.as_ref().map(|e| lower_plain(e, "WHERE")).transpose()?;
    let order_by = match &q.order_by {
        None => Vec::new(),
        Some(ob) => lower_order_by(ob)?,
    };
    let (limit, offset) = match &q.limit_clause {
        None => (None, None),
        Some(sp::LimitClause::LimitOffset { limit, offset, limit_by }) => {
            if !limit_by.is_empty() {
                return unsupported("LIMIT BY");
            }
            (
                limit.as_ref().map(lower_count).transpose()?,
                offset.as_ref().map(|o| lower_count(&o.value)).transpose()?,
            )
        }
        Some(sp::LimitClause::OffsetCommaLimit { .. }) => return unsupported("LIMIT offset, count"),
    };
    Ok(Statement::Select(Select { from, projection, filter, group_by, order_by, limit, offset }))
}

fn lower_order_by(ob: &sp::OrderBy) -> DbResult<Vec<OrderBy>> {
    if ob.interpolate.is_some() {
        return unsupported("INTERPOLATE");
    }
    let sp::OrderByKind::Expressions(items) = &ob.kind else {
        return unsupported("ORDER BY ALL");
    };
    items
        .iter()
        .map(|o| {
            if o.with_fill.is_some() {
                return unsupported("WITH FILL");
            }
            let asc = match &o.options.sort {
                None | Some(sp::OrderBySort::Asc) => true,
                Some(sp::OrderBySort::Desc) => false,
                Some(_) => return unsupported("ORDER BY USING"),
            };
            Ok(OrderBy { expr: lower_expr(&o.expr)?, asc, nulls_first: o.options.nulls_first })
        })
        .collect()
}

/// LIMIT / OFFSET operand: a non-negative integer literal.
fn lower_count(e: &sp::Expr) -> DbResult<u64> {
    let bad = || DbError::Syntax("LIMIT must be a non-negative integer".into());
    match e {
        sp::Expr::Value(v) => match &v.value {
            sp::Value::Number(s, _) => s.to_string().parse::<u64>().map_err(|_| bad()),
            _ => Err(bad()),
        },
        _ => Err(bad()),
    }
}

fn lower_update(u: &sp::Update) -> DbResult<Statement> {
    if u.from.is_some()
        || u.returning.is_some()
        || !u.order_by.is_empty()
        || u.limit.is_some()
        || u.output.is_some()
        || u.or.is_some()
        || u.on_cluster.is_some()
    {
        return unsupported("UPDATE clause");
    }
    let table = single_table(std::slice::from_ref(&u.table))?;
    let mut assignments: Vec<(String, Expr)> = Vec::new();
    for a in &u.assignments {
        let sp::AssignmentTarget::ColumnName(n) = &a.target else {
            return unsupported("tuple assignment");
        };
        let Some(sp::ObjectNamePart::Identifier(i)) = n.0.last() else {
            return unsupported("assignment target");
        };
        let col = ident(i);
        if assignments.iter().any(|(c, _)| *c == col) {
            return Err(DbError::Syntax(format!("column assigned twice: {col}")));
        }
        assignments.push((col, lower_plain(&a.value, "UPDATE")?));
    }
    let filter = u.selection.as_ref().map(|e| lower_plain(e, "WHERE")).transpose()?;
    Ok(Statement::Update { table, assignments, filter })
}

fn lower_delete(d: &sp::Delete) -> DbResult<Statement> {
    if !d.tables.is_empty()
        || d.using.is_some()
        || d.returning.is_some()
        || !d.order_by.is_empty()
        || d.limit.is_some()
    {
        return unsupported("DELETE clause");
    }
    let (sp::FromTable::WithFromKeyword(from) | sp::FromTable::WithoutKeyword(from)) = &d.from;
    let table = single_table(from)?;
    let filter = d.selection.as_ref().map(|e| lower_plain(e, "WHERE")).transpose()?;
    Ok(Statement::Delete { table, filter })
}

/// `text` may carry a leading '-' (folded unary minus) so that i64::MIN parses.
fn lower_number(text: &str) -> DbResult<Expr> {
    if text.contains(['.', 'e', 'E']) {
        return unsupported("decimal");
    }
    text.parse::<i64>()
        .map(|n| Expr::Literal(Value::Int(n)))
        .map_err(|_| DbError::TypeMismatch(format!("integer out of range: {text}")))
}

fn contains_agg(e: &Expr) -> bool {
    match e {
        Expr::Aggregate { .. } => true,
        Expr::Binary { left, right, .. } => contains_agg(left) || contains_agg(right),
        Expr::Not(x) | Expr::Neg(x) | Expr::IsNull { expr: x, .. } => contains_agg(x),
        Expr::Literal(_) | Expr::Column(_) => false,
    }
}

/// Lowers an expression from a clause where aggregates are illegal.
fn lower_plain(e: &sp::Expr, clause: &str) -> DbResult<Expr> {
    let x = lower_expr(e)?;
    if contains_agg(&x) {
        return Err(DbError::Syntax(format!("aggregate functions are not allowed in {clause}")));
    }
    Ok(x)
}

fn lower_aggregate(f: &sp::Function) -> DbResult<Expr> {
    let name = match f.name.0.as_slice() {
        [sp::ObjectNamePart::Identifier(i)] => ident(i),
        _ => return unsupported("qualified function name"),
    };
    let func = match name.as_str() {
        "count" => AggFunc::Count,
        "sum" => AggFunc::Sum,
        "min" => AggFunc::Min,
        "max" => AggFunc::Max,
        _ => return unsupported(&format!("function {name}")),
    };
    if f.over.is_some() || f.filter.is_some() || !f.within_group.is_empty() || f.null_treatment.is_some() {
        return unsupported("aggregate modifier");
    }
    if !matches!(f.parameters, sp::FunctionArguments::None) {
        return unsupported("parametric function");
    }
    let sp::FunctionArguments::List(l) = &f.args else {
        return unsupported("aggregate arguments");
    };
    if matches!(l.duplicate_treatment, Some(sp::DuplicateTreatment::Distinct)) {
        return unsupported("DISTINCT in aggregate");
    }
    if !l.clauses.is_empty() {
        return unsupported("clause inside aggregate arguments");
    }
    let [sp::FunctionArg::Unnamed(a)] = l.args.as_slice() else {
        return unsupported("aggregate must take exactly one argument");
    };
    let arg = match a {
        sp::FunctionArgExpr::Wildcard if func == AggFunc::Count => None,
        sp::FunctionArgExpr::Expr(e) => {
            let x = lower_expr(e)?;
            if contains_agg(&x) {
                return unsupported("nested aggregate");
            }
            Some(Box::new(x))
        }
        _ => return unsupported("aggregate argument"),
    };
    Ok(Expr::Aggregate { func, arg })
}

fn lower_expr(e: &sp::Expr) -> DbResult<Expr> {
    match e {
        sp::Expr::Function(f) => lower_aggregate(f),
        sp::Expr::Identifier(i) => Ok(Expr::Column(ident(i))),
        sp::Expr::CompoundIdentifier(parts) => match parts.last() {
            Some(i) => Ok(Expr::Column(ident(i))),
            None => unsupported("empty identifier"),
        },
        sp::Expr::Value(v) => match &v.value {
            sp::Value::Number(s, _) => lower_number(&s.to_string()),
            sp::Value::SingleQuotedString(s) => Ok(Expr::Literal(Value::Text(s.clone()))),
            sp::Value::Boolean(b) => Ok(Expr::Literal(Value::Bool(*b))),
            sp::Value::Null => Ok(Expr::Literal(Value::Null)),
            _ => unsupported("literal"),
        },
        sp::Expr::BinaryOp { left, op, right } => {
            use sp::BinaryOperator as B;
            let op = match op {
                B::Eq => BinaryOp::Eq,
                B::NotEq => BinaryOp::NotEq,
                B::Lt => BinaryOp::Lt,
                B::LtEq => BinaryOp::LtEq,
                B::Gt => BinaryOp::Gt,
                B::GtEq => BinaryOp::GtEq,
                B::And => BinaryOp::And,
                B::Or => BinaryOp::Or,
                B::Plus => BinaryOp::Plus,
                B::Minus => BinaryOp::Minus,
                B::Multiply => BinaryOp::Multiply,
                B::Divide => BinaryOp::Divide,
                B::Modulo => BinaryOp::Modulo,
                other => return unsupported(&format!("operator {other}")),
            };
            Ok(Expr::Binary { left: Box::new(lower_expr(left)?), op, right: Box::new(lower_expr(right)?) })
        }
        sp::Expr::UnaryOp { op: sp::UnaryOperator::Not, expr } => Ok(Expr::Not(Box::new(lower_expr(expr)?))),
        sp::Expr::UnaryOp { op: sp::UnaryOperator::Minus, expr } => match &**expr {
            sp::Expr::Value(v) => match &v.value {
                sp::Value::Number(s, _) => lower_number(&format!("-{s}")),
                _ => Ok(Expr::Neg(Box::new(lower_expr(expr)?))),
            },
            _ => Ok(Expr::Neg(Box::new(lower_expr(expr)?))),
        },
        sp::Expr::IsNull(x) => Ok(Expr::IsNull { expr: Box::new(lower_expr(x)?), negated: false }),
        sp::Expr::IsNotNull(x) => Ok(Expr::IsNull { expr: Box::new(lower_expr(x)?), negated: true }),
        sp::Expr::Nested(x) => lower_expr(x),
        _ => unsupported(&format!("expression {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(sql: &str) -> Statement {
        let mut v = parse(sql).unwrap();
        assert_eq!(v.len(), 1);
        v.remove(0)
    }

    fn col(n: &str) -> Box<Expr> {
        Box::new(Expr::Column(n.into()))
    }

    fn int(n: i64) -> Box<Expr> {
        Box::new(Expr::Literal(Value::Int(n)))
    }

    fn bin(l: Box<Expr>, op: BinaryOp, r: Box<Expr>) -> Box<Expr> {
        Box::new(Expr::Binary { left: l, op, right: r })
    }

    fn is_unsupported(sql: &str) {
        assert!(matches!(parse(sql), Err(DbError::Unsupported(_))), "expected Unsupported: {sql}");
    }

    fn is_syntax(sql: &str) {
        assert!(matches!(parse(sql), Err(DbError::Syntax(_))), "expected Syntax: {sql}");
    }

    #[test]
    fn create_table() {
        let s = one("CREATE TABLE IF NOT EXISTS Users (Id BIGINT PRIMARY KEY, name VARCHAR(10) NOT NULL, bio TEXT NULL, ok BOOL)");
        assert_eq!(
            s,
            Statement::CreateTable {
                name: "users".into(),
                columns: vec![
                    Column { name: "id".into(), data_type: DataType::Int, nullable: false },
                    Column { name: "name".into(), data_type: DataType::Text, nullable: false },
                    Column { name: "bio".into(), data_type: DataType::Text, nullable: true },
                    Column { name: "ok".into(), data_type: DataType::Bool, nullable: true },
                ],
                if_not_exists: true,
            }
        );
    }

    #[test]
    fn insert() {
        assert_eq!(
            one("INSERT INTO t (a, B) VALUES (1, 'x'), (NULL, TRUE)"),
            Statement::Insert {
                table: "t".into(),
                columns: Some(vec!["a".into(), "b".into()]),
                rows: vec![
                    vec![Expr::Literal(Value::Int(1)), Expr::Literal(Value::Text("x".into()))],
                    vec![Expr::Literal(Value::Null), Expr::Literal(Value::Bool(true))],
                ],
            }
        );
        match one("INSERT INTO t VALUES (1)") {
            Statement::Insert { columns, .. } => assert_eq!(columns, None),
            _ => panic!(),
        }
    }

    #[test]
    fn select_and_delete() {
        assert_eq!(
            one("SELECT *, t.*, a AS X, 1 + 1 FROM t AS u WHERE a = 1"),
            Statement::Select(Select {
                from: Some("t".into()),
                projection: vec![
                    SelectItem::Wildcard,
                    SelectItem::Wildcard,
                    SelectItem::Expr { expr: *col("a"), alias: Some("x".into()) },
                    SelectItem::Expr { expr: *bin(int(1), BinaryOp::Plus, int(1)), alias: None },
                ],
                filter: Some(*bin(col("a"), BinaryOp::Eq, int(1))),
                group_by: vec![],
                order_by: vec![],
                limit: None,
                offset: None,
            })
        );
        assert_eq!(
            one("SELECT 1"),
            Statement::Select(Select {
                from: None,
                projection: vec![SelectItem::Expr { expr: *int(1), alias: None }],
                filter: None,
                group_by: vec![],
                order_by: vec![],
                limit: None,
                offset: None,
            })
        );
        assert_eq!(one("DELETE FROM t"), Statement::Delete { table: "t".into(), filter: None });
        assert_eq!(
            one("DELETE FROM t WHERE t.a <> 2"),
            Statement::Delete { table: "t".into(), filter: Some(*bin(col("a"), BinaryOp::NotEq, int(2))) }
        );
    }

    #[test]
    fn multi_statement() {
        let v = parse("DELETE FROM a; SELECT 1;").unwrap();
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn precedence() {
        let Statement::Select(Select { filter, .. }) = one("SELECT 1 FROM t WHERE a + 1 * 2 = 3 AND NOT b") else {
            panic!()
        };
        let lhs = bin(bin(col("a"), BinaryOp::Plus, bin(int(1), BinaryOp::Multiply, int(2))), BinaryOp::Eq, int(3));
        assert_eq!(filter, Some(*bin(lhs, BinaryOp::And, Box::new(Expr::Not(col("b"))))));
    }

    #[test]
    fn literals() {
        let Statement::Insert { rows, .. } = one("INSERT INTO t VALUES (-5, -9223372036854775808, 'it''s', - a, (7))") else {
            panic!()
        };
        assert_eq!(
            rows[0],
            vec![
                Expr::Literal(Value::Int(-5)),
                Expr::Literal(Value::Int(i64::MIN)),
                Expr::Literal(Value::Text("it's".into())),
                Expr::Neg(col("a")),
                Expr::Literal(Value::Int(7)),
            ]
        );
        assert!(matches!(parse("SELECT 9223372036854775808"), Err(DbError::TypeMismatch(_))));
    }

    #[test]
    fn is_null() {
        let Statement::Select(Select { filter, .. }) = one("SELECT 1 FROM t WHERE a IS NOT NULL OR b IS NULL") else {
            panic!()
        };
        let l = Box::new(Expr::IsNull { expr: col("a"), negated: true });
        let r = Box::new(Expr::IsNull { expr: col("b"), negated: false });
        assert_eq!(filter, Some(*bin(l, BinaryOp::Or, r)));
    }

    #[test]
    fn unsupported_cases() {
        for sql in [
            "CREATE TABLE t (a INT DEFAULT 1)",
            "CREATE TABLE t (a INT UNIQUE)",
            "CREATE TABLE t (a FLOAT)",
            "CREATE TABLE t AS SELECT 1",
            "CREATE TABLE s.t (a INT)",
            "INSERT INTO t SELECT 1",
            "INSERT INTO t VALUES (1) RETURNING a",
            "INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING",
            "SELECT * FROM a JOIN b ON a.x = b.x",
            "SELECT * FROM a, b",
            "SELECT * FROM (SELECT 1) x",
            "SELECT a FROM t GROUP BY a HAVING a > 1",
            "SELECT DISTINCT a FROM t",
            "SELECT a FROM t GROUP BY ALL",
            "SELECT a FROM t GROUP BY ROLLUP (a)",
            "SELECT a FROM t LIMIT 1, 2",
            "SELECT a FROM t FETCH FIRST 1 ROWS ONLY",
            "INSERT INTO t VALUES (1) LIMIT 1",
            "INSERT INTO t VALUES (1) ORDER BY 1",
            "SELECT avg(a) FROM t",
            "SELECT count(DISTINCT a) FROM t",
            "SELECT count(a) FILTER (WHERE a > 1) FROM t",
            "SELECT count(a) OVER () FROM t",
            "SELECT sum(*) FROM t",
            "SELECT sum(a, b) FROM t",
            "SELECT count() FROM t",
            "SELECT sum(max(a)) FROM t",
            "SELECT s.count(*) FROM t",
            "UPDATE t SET a = 1 FROM u",
            "UPDATE t SET a = 1 RETURNING a",
            "UPDATE t JOIN u ON t.a = u.a SET a = 1",
            "UPDATE t SET (a, b) = (1, 2)",
            "SELECT 1 UNION SELECT 2",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "DELETE FROM t USING u",
            "DELETE FROM t RETURNING a",
            "DELETE FROM t LIMIT 1",
            "DROP TABLE t",
            "SELECT 1.5",
            "SELECT 'a' || 'b'",
            "SELECT a IN (1, 2) FROM t",
            "SELECT a FROM s.t",
        ] {
            is_unsupported(sql);
        }
    }

    fn sel(sql: &str) -> Select {
        let Statement::Select(s) = one(sql) else { panic!() };
        s
    }

    fn ob(expr: Expr, asc: bool, nulls_first: Option<bool>) -> OrderBy {
        OrderBy { expr, asc, nulls_first }
    }

    #[test]
    fn order_by() {
        let s = sel("SELECT a, b FROM t ORDER BY a, b DESC, a ASC NULLS FIRST, b DESC NULLS LAST, 2");
        assert_eq!(
            s.order_by,
            vec![
                ob(*col("a"), true, None),
                ob(*col("b"), false, None),
                ob(*col("a"), true, Some(true)),
                ob(*col("b"), false, Some(false)),
                ob(*int(2), true, None),
            ]
        );
    }

    #[test]
    fn limit_offset() {
        let s = sel("SELECT a FROM t LIMIT 5");
        assert_eq!((s.limit, s.offset), (Some(5), None));
        let s = sel("SELECT a FROM t LIMIT 5 OFFSET 2");
        assert_eq!((s.limit, s.offset), (Some(5), Some(2)));
        let s = sel("SELECT a FROM t OFFSET 3");
        assert_eq!((s.limit, s.offset), (None, Some(3)));
        let s = sel("SELECT a FROM t LIMIT ALL OFFSET 1");
        assert_eq!((s.limit, s.offset), (None, Some(1)));
        for sql in [
            "SELECT a FROM t LIMIT -1",
            "SELECT a FROM t LIMIT a",
            "SELECT a FROM t LIMIT 1.5",
            "SELECT a FROM t LIMIT 1 OFFSET -1",
            "SELECT a FROM t LIMIT 'x'",
        ] {
            is_syntax(sql);
        }
    }

    #[test]
    fn aggregates() {
        let s = sel("SELECT COUNT(*), count(a), SUM(a + 1), Min(a), max(a) FROM t GROUP BY a, b + 1");
        let agg = |func, arg: Option<Box<Expr>>| SelectItem::Expr { expr: Expr::Aggregate { func, arg }, alias: None };
        assert_eq!(
            s.projection,
            vec![
                agg(AggFunc::Count, None),
                agg(AggFunc::Count, Some(col("a"))),
                agg(AggFunc::Sum, Some(bin(col("a"), BinaryOp::Plus, int(1)))),
                agg(AggFunc::Min, Some(col("a"))),
                agg(AggFunc::Max, Some(col("a"))),
            ]
        );
        assert_eq!(s.group_by, vec![*col("a"), *bin(col("b"), BinaryOp::Plus, int(1))]);
        // aggregates are fine in ORDER BY
        let s = sel("SELECT a FROM t GROUP BY a ORDER BY count(*) DESC");
        assert_eq!(s.order_by[0].expr, Expr::Aggregate { func: AggFunc::Count, arg: None });
    }

    #[test]
    fn aggregate_misplaced() {
        for sql in [
            "SELECT a FROM t WHERE count(*) > 1",
            "SELECT a FROM t GROUP BY sum(a)",
            "DELETE FROM t WHERE max(a) = 1",
            "UPDATE t SET a = sum(a)",
            "UPDATE t SET a = 1 WHERE count(*) = 1",
            "INSERT INTO t VALUES (count(*))",
        ] {
            is_syntax(sql);
        }
    }

    #[test]
    fn update() {
        assert_eq!(
            one("UPDATE T SET A = a + 1, t.b = 'x' WHERE c = 2"),
            Statement::Update {
                table: "t".into(),
                assignments: vec![
                    ("a".into(), *bin(col("a"), BinaryOp::Plus, int(1))),
                    ("b".into(), Expr::Literal(Value::Text("x".into()))),
                ],
                filter: Some(*bin(col("c"), BinaryOp::Eq, int(2))),
            }
        );
        match one("UPDATE t SET a = NULL") {
            Statement::Update { filter, .. } => assert_eq!(filter, None),
            _ => panic!(),
        }
        is_syntax("UPDATE t SET a = 1, A = 2");
    }

    #[test]
    fn errors() {
        is_syntax("this is not sql");
        is_syntax("SELEC * FROM");
        is_syntax("");
        is_syntax("CREATE TABLE t (a INT, a TEXT)");
        is_syntax("CREATE TABLE t ()");
    }
}
