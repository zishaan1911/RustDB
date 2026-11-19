//! SQL text -> `ast::Statement`s, via sqlparser-rs (GenericDialect).

use sqlparser::ast as sp;
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

use crate::catalog::{Column, DataType};
use crate::error::{DbError, DbResult};
use crate::executor::value::Value;
use crate::sql::parser::ast::{
    AggFunc, BinaryOp, Expr, Join, JoinKind, OrderBy, ScalarFunc, Select, SelectItem, Statement, TableRef,
};

/// Parse one or more `;`-separated statements.
/// `DbError::Syntax` if sqlparser rejects the text or it is empty;
/// `DbError::Unsupported` for valid SQL outside the supported subset.
/// `TRAIN MODEL`, `DROP MODEL` and `VACUUM` are not known to sqlparser and are parsed by hand.
pub fn parse(sql: &str) -> DbResult<Vec<Statement>> {
    let mut out = Vec::new();
    for piece in split_statements(sql) {
        if piece.trim().is_empty() {
            continue;
        }
        if is_custom(piece) {
            out.push(parse_custom(piece)?);
        } else {
            let stmts = Parser::parse_sql(&GenericDialect {}, piece).map_err(syntax)?;
            for s in &stmts {
                out.push(lower_statement(s)?);
            }
        }
    }
    if out.is_empty() {
        return Err(DbError::Syntax("empty query".into()));
    }
    Ok(out)
}

fn syntax(e: impl std::fmt::Display) -> DbError {
    DbError::Syntax(e.to_string())
}

/// Splits on `;` outside single-quoted strings (a `''` escape toggles twice, so it needs no care).
fn split_statements(sql: &str) -> Vec<&str> {
    let (mut out, mut start, mut quoted) = (Vec::new(), 0, false);
    for (i, c) in sql.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&sql[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&sql[start..]);
    out
}

fn is_custom(piece: &str) -> bool {
    let mut w = piece.split_whitespace().map(str::to_lowercase);
    matches!(
        (w.next().as_deref(), w.next().as_deref()),
        (Some("train" | "drop"), Some("model")) | (Some("vacuum"), _)
    )
}

#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    Num(String),
    Str(String),
    Punct(char),
}

/// Tokens with their byte range in `sql`. Any character that is not a word, number or string
/// is a one-character `Punct`, so a WHERE expression can still be sliced out as raw text.
fn tokenize(sql: &str) -> DbResult<Vec<(Tok, usize, usize)>> {
    let b: Vec<(usize, char)> = sql.char_indices().collect();
    let at = |j: usize| b.get(j).map_or(sql.len(), |x| x.0);
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let (start, c) = b[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let tok = if c.is_alphabetic() || c == '_' {
            while j < b.len() && (b[j].1.is_alphanumeric() || b[j].1 == '_') {
                j += 1;
            }
            Tok::Word(sql[start..at(j)].to_string())
        } else if c.is_ascii_digit() {
            while j < b.len() && (b[j].1.is_ascii_digit() || b[j].1 == '.') {
                j += 1;
            }
            if j < b.len() && matches!(b[j].1, 'e' | 'E') {
                let mut k = j + 1;
                if k < b.len() && matches!(b[k].1, '+' | '-') {
                    k += 1;
                }
                if k < b.len() && b[k].1.is_ascii_digit() {
                    j = k;
                    while j < b.len() && b[j].1.is_ascii_digit() {
                        j += 1;
                    }
                }
            }
            Tok::Num(sql[start..at(j)].to_string())
        } else if c == '\'' {
            let mut s = String::new();
            loop {
                match b.get(j) {
                    None => return Err(DbError::Syntax("unterminated string literal".into())),
                    Some((_, '\'')) if matches!(b.get(j + 1), Some((_, '\''))) => {
                        s.push('\'');
                        j += 2;
                    }
                    Some((_, '\'')) => {
                        j += 1;
                        break;
                    }
                    Some((_, ch)) => {
                        s.push(*ch);
                        j += 1;
                    }
                }
            }
            Tok::Str(s)
        } else {
            Tok::Punct(c)
        };
        out.push((tok, start, at(j)));
        i = j;
    }
    Ok(out)
}

struct Cur<'a> {
    sql: &'a str,
    toks: Vec<(Tok, usize, usize)>,
    pos: usize,
}

impl Cur<'_> {
    fn kw(&self, k: &str) -> bool {
        matches!(self.toks.get(self.pos), Some((Tok::Word(w), ..)) if w.eq_ignore_ascii_case(k))
    }

    fn eat_kw(&mut self, k: &str) -> bool {
        let hit = self.kw(k);
        self.pos += hit as usize;
        hit
    }

    fn expect_kw(&mut self, k: &str) -> DbResult<()> {
        if self.eat_kw(k) {
            Ok(())
        } else {
            self.fail(&k.to_uppercase())
        }
    }

    fn eat_punct(&mut self, c: char) -> bool {
        let hit = matches!(self.toks.get(self.pos), Some((Tok::Punct(p), ..)) if *p == c);
        self.pos += hit as usize;
        hit
    }

    fn expect_punct(&mut self, c: char) -> DbResult<()> {
        if self.eat_punct(c) {
            Ok(())
        } else {
            self.fail(&format!("'{c}'"))
        }
    }

    fn fail<T>(&self, want: &str) -> DbResult<T> {
        let got = self.toks.get(self.pos).map_or("end of input", |t| &self.sql[t.1..t.2]);
        Err(DbError::Syntax(format!("expected {want}, found {got}")))
    }

    fn name(&mut self) -> DbResult<String> {
        let Some((Tok::Word(w), ..)) = self.toks.get(self.pos) else {
            return self.fail("a name");
        };
        let w = w.to_lowercase();
        self.pos += 1;
        Ok(w)
    }

    fn end(&self) -> DbResult<()> {
        if self.pos == self.toks.len() {
            Ok(())
        } else {
            self.fail("end of statement")
        }
    }

    /// A WITH-option value: an optionally negative number, a string, or true/false.
    fn literal(&mut self) -> DbResult<Value> {
        let neg = self.eat_punct('-');
        let v = match self.toks.get(self.pos) {
            Some((Tok::Num(n), ..)) => number_value(&if neg { format!("-{n}") } else { n.clone() })?,
            Some((Tok::Str(s), ..)) if !neg => Value::Text(s.clone()),
            Some((Tok::Word(w), ..)) if !neg && w.eq_ignore_ascii_case("true") => Value::Bool(true),
            Some((Tok::Word(w), ..)) if !neg && w.eq_ignore_ascii_case("false") => Value::Bool(false),
            _ => return self.fail("a literal"),
        };
        self.pos += 1;
        Ok(v)
    }
}

fn parse_custom(sql: &str) -> DbResult<Statement> {
    let mut c = Cur { sql, toks: tokenize(sql)?, pos: 0 };
    if c.eat_kw("vacuum") {
        return if c.end().is_ok() { Ok(Statement::Vacuum) } else { unsupported("VACUUM options") };
    }
    if c.eat_kw("drop") {
        c.expect_kw("model")?;
        let if_exists = c.eat_kw("if");
        if if_exists {
            c.expect_kw("exists")?;
        }
        let name = c.name()?;
        c.end()?;
        return Ok(Statement::DropModel { name, if_exists });
    }
    parse_train(&mut c)
}

fn parse_train(c: &mut Cur) -> DbResult<Statement> {
    c.expect_kw("train")?;
    c.expect_kw("model")?;
    let name = c.name()?;
    c.expect_kw("using")?;
    let algorithm = c.name()?;
    c.expect_kw("from")?;
    let table = c.name()?;
    c.expect_kw("features")?;
    c.expect_punct('(')?;
    let mut features = vec![c.name()?];
    while c.eat_punct(',') {
        features.push(c.name()?);
    }
    c.expect_punct(')')?;
    let target = if c.eat_kw("target") { Some(c.name()?) } else { None };
    let filter = if c.kw("where") {
        let from = c.toks[c.pos].2;
        c.pos += 1;
        // The expression runs up to a top-level `WITH (` or the end of the statement.
        let mut depth = 0i32;
        let mut end = c.toks.len();
        for k in c.pos..c.toks.len() {
            match &c.toks[k].0 {
                Tok::Punct('(') => depth += 1,
                Tok::Punct(')') => depth -= 1,
                Tok::Word(w)
                    if depth == 0
                        && w.eq_ignore_ascii_case("with")
                        && matches!(c.toks.get(k + 1), Some((Tok::Punct('('), ..))) =>
                {
                    end = k;
                    break;
                }
                _ => {}
            }
        }
        let to = c.toks.get(end).map_or(c.sql.len(), |t| t.1);
        c.pos = end;
        Some(lower_where(&c.sql[from..to])?)
    } else {
        None
    };
    let mut options = Vec::new();
    if c.eat_kw("with") {
        c.expect_punct('(')?;
        loop {
            let key = c.name()?;
            c.expect_punct('=')?;
            options.push((key, c.literal()?));
            if !c.eat_punct(',') {
                break;
            }
        }
        c.expect_punct(')')?;
    }
    c.end()?;
    Ok(Statement::TrainModel { name, algorithm, table, features, target, filter, options })
}

fn lower_where(text: &str) -> DbResult<Expr> {
    let dialect = GenericDialect {};
    let mut p = Parser::new(&dialect).try_with_sql(text).map_err(syntax)?;
    let e = p.parse_expr().map_err(syntax)?;
    if p.peek_token().token != Token::EOF {
        return Err(DbError::Syntax("unexpected text after the WHERE expression".into()));
    }
    lower_plain(&e, "WHERE")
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
        sp::Statement::Drop { object_type, if_exists, names, cascade, restrict: _, purge, temporary, table } => {
            if *cascade || *purge || *temporary || table.is_some() {
                return unsupported("DROP modifier");
            }
            let [name] = names.as_slice() else {
                return unsupported("DROP of more than one object");
            };
            let (name, if_exists) = (object_name(name)?, *if_exists);
            match object_type {
                sp::ObjectType::Table => Ok(Statement::DropTable { name, if_exists }),
                sp::ObjectType::Index => Ok(Statement::DropIndex { name, if_exists }),
                _ => unsupported("DROP of this object type"),
            }
        }
        sp::Statement::CreateIndex(ci) => lower_create_index(ci),
        _ => unsupported("statement"),
    }
}

fn lower_create_index(ci: &sp::CreateIndex) -> DbResult<Statement> {
    if ci.unique
        || ci.concurrently
        || ci.r#async
        || ci.using.is_some()
        || ci.predicate.is_some()
        || !ci.include.is_empty()
        || !ci.with.is_empty()
        || ci.nulls_distinct.is_some()
        || !ci.index_options.is_empty()
        || !ci.alter_options.is_empty()
    {
        return unsupported("CREATE INDEX modifier");
    }
    let Some(name) = &ci.name else {
        return Err(DbError::Syntax("CREATE INDEX needs a name".into()));
    };
    let [c] = ci.columns.as_slice() else {
        return unsupported("index on other than exactly one column");
    };
    let sp::Expr::Identifier(col) = &c.column.expr else {
        return unsupported("index on an expression");
    };
    if c.operator_class.is_some() || c.column.options.sort.is_some() || c.column.options.nulls_first.is_some() {
        return unsupported("index column modifier");
    }
    Ok(Statement::CreateIndex {
        name: object_name(name)?,
        table: object_name(&ci.table_name)?,
        column: ident(col),
        if_not_exists: ci.if_not_exists,
    })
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
        T::Double(_)
        | T::DoublePrecision
        | T::Float(_)
        | T::Float4
        | T::Float8
        | T::Real
        | T::Decimal(_)
        | T::Numeric(_)
        | T::Dec(_) => Ok(DataType::Float),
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

/// The single plain table of an UPDATE/DELETE target, or an error for joins/subqueries/functions.
fn single_table(from: &[sp::TableWithJoins]) -> DbResult<String> {
    let [t] = from else {
        return unsupported("more than one table in FROM");
    };
    if !t.joins.is_empty() {
        return unsupported("JOIN");
    }
    table_ref(&t.relation).map(|r| r.name)
}

fn table_ref(t: &sp::TableFactor) -> DbResult<TableRef> {
    match t {
        sp::TableFactor::Table { name, alias, args: None, .. } => {
            if alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
                return unsupported("column aliases");
            }
            Ok(TableRef { name: object_name(name)?, alias: alias.as_ref().map(|a| ident(&a.name)) })
        }
        sp::TableFactor::Table { .. } => unsupported("table function"),
        _ => unsupported("subquery or derived table"),
    }
}

fn lower_joins(js: &[sp::Join]) -> DbResult<Vec<Join>> {
    use sp::JoinOperator as J;
    js.iter()
        .map(|j| {
            if j.global {
                return unsupported("GLOBAL join");
            }
            let (kind, constraint) = match &j.join_operator {
                J::Join(c) | J::Inner(c) => (JoinKind::Inner, c),
                J::Left(c) | J::LeftOuter(c) => (JoinKind::Left, c),
                J::CrossJoin(c) => (JoinKind::Cross, c),
                _ => return unsupported("join type"),
            };
            let on = match (kind, constraint) {
                (JoinKind::Cross, sp::JoinConstraint::None) => None,
                (JoinKind::Cross, _) => return unsupported("CROSS JOIN constraint"),
                (_, sp::JoinConstraint::On(e)) => Some(lower_plain(e, "ON")?),
                (_, sp::JoinConstraint::None) => return Err(DbError::Syntax("JOIN requires an ON condition".into())),
                _ => return unsupported("NATURAL or USING join"),
            };
            Ok(Join { kind, table: table_ref(&j.relation)?, on })
        })
        .collect()
}

/// First table plus its joins; further comma-separated tables become Cross joins.
fn lower_from(from: &[sp::TableWithJoins]) -> DbResult<(Option<TableRef>, Vec<Join>)> {
    let Some((first, rest)) = from.split_first() else {
        return Ok((None, Vec::new()));
    };
    let mut joins = lower_joins(&first.joins)?;
    for t in rest {
        joins.push(Join { kind: JoinKind::Cross, table: table_ref(&t.relation)?, on: None });
        joins.extend(lower_joins(&t.joins)?);
    }
    Ok((Some(table_ref(&first.relation)?), joins))
}

fn lower_select(q: &sp::Query) -> DbResult<Statement> {
    let sp::SetExpr::Select(s) = plain_body(q, true)? else {
        return unsupported("set operation or non-SELECT query");
    };
    let distinct = match &s.distinct {
        None | Some(sp::Distinct::All) => false,
        Some(sp::Distinct::Distinct) => true,
        Some(sp::Distinct::On(_)) => return unsupported("DISTINCT ON"),
    };
    if s.top.is_some() || s.into.is_some() || !s.lateral_views.is_empty() || s.prewhere.is_some() {
        return unsupported("SELECT clause");
    }
    let group_by = match &s.group_by {
        sp::GroupByExpr::Expressions(e, m) if m.is_empty() => {
            e.iter().map(|x| lower_plain(x, "GROUP BY")).collect::<DbResult<Vec<_>>>()?
        }
        _ => return unsupported("GROUP BY ALL or modifier"),
    };
    let having = s.having.as_ref().map(lower_expr).transpose()?;
    if s.qualify.is_some() || !s.cluster_by.is_empty() || !s.distribute_by.is_empty() || !s.sort_by.is_empty() {
        return unsupported("SELECT clause");
    }
    let (from, joins) = lower_from(&s.from)?;
    let projection = s
        .projection
        .iter()
        .map(|item| match item {
            sp::SelectItem::UnnamedExpr(e) => Ok(SelectItem::Expr { expr: lower_expr(e)?, alias: None }),
            sp::SelectItem::ExprWithAlias { expr, alias } => {
                Ok(SelectItem::Expr { expr: lower_expr(expr)?, alias: Some(ident(alias)) })
            }
            sp::SelectItem::Wildcard(_) => Ok(SelectItem::Wildcard),
            sp::SelectItem::QualifiedWildcard(sp::SelectItemQualifiedWildcardKind::ObjectName(n), _) => {
                Ok(SelectItem::QualifiedWildcard(object_name(n)?))
            }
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
    Ok(Statement::Select(Select { distinct, from, joins, projection, filter, group_by, having, order_by, limit, offset }))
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
    number_value(text).map(Expr::Literal)
}

/// Integers stay Int; a `.` or exponent makes a finite Float.
fn number_value(text: &str) -> DbResult<Value> {
    if text.contains(['.', 'e', 'E']) {
        return match text.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Value::Float(f)),
            _ => Err(DbError::Syntax(format!("invalid number: {text}"))),
        };
    }
    text.parse::<i64>()
        .map(Value::Int)
        .map_err(|_| DbError::TypeMismatch(format!("integer out of range: {text}")))
}

/// True if `f` holds for `e` or any sub-expression.
fn any_node(e: &Expr, f: &impl Fn(&Expr) -> bool) -> bool {
    if f(e) {
        return true;
    }
    match e {
        Expr::Literal(_) | Expr::Column(_) => false,
        Expr::Binary { left, right, .. } => any_node(left, f) || any_node(right, f),
        Expr::Not(x) | Expr::Neg(x) | Expr::IsNull { expr: x, .. } | Expr::Cast { expr: x, .. } => any_node(x, f),
        Expr::InList { expr, list, .. } => any_node(expr, f) || list.iter().any(|x| any_node(x, f)),
        Expr::Between { expr, low, high, .. } => any_node(expr, f) || any_node(low, f) || any_node(high, f),
        Expr::Like { expr, pattern, .. } => any_node(expr, f) || any_node(pattern, f),
        Expr::Function { args, .. } | Expr::Predict { args, .. } => args.iter().any(|x| any_node(x, f)),
        Expr::Aggregate { arg, .. } => arg.as_deref().is_some_and(|x| any_node(x, f)),
    }
}

fn contains_agg(e: &Expr) -> bool {
    any_node(e, &|x| matches!(x, Expr::Aggregate { .. }))
}

/// Lowers an expression from a clause where aggregates are illegal.
fn lower_plain(e: &sp::Expr, clause: &str) -> DbResult<Expr> {
    let x = lower_expr(e)?;
    if contains_agg(&x) {
        return Err(DbError::Syntax(format!("aggregate functions are not allowed in {clause}")));
    }
    Ok(x)
}

/// The positional arguments of a function call, after rejecting every modifier.
fn func_args(f: &sp::Function) -> DbResult<&[sp::FunctionArg]> {
    if f.over.is_some() || f.filter.is_some() || !f.within_group.is_empty() || f.null_treatment.is_some() {
        return unsupported("function modifier");
    }
    if !matches!(f.parameters, sp::FunctionArguments::None) {
        return unsupported("parametric function");
    }
    let sp::FunctionArguments::List(l) = &f.args else {
        return unsupported("function arguments");
    };
    if matches!(l.duplicate_treatment, Some(sp::DuplicateTreatment::Distinct)) {
        return unsupported("DISTINCT in function call");
    }
    if !l.clauses.is_empty() {
        return unsupported("clause inside function arguments");
    }
    Ok(&l.args)
}

fn plain_arg(a: &sp::FunctionArg) -> DbResult<&sp::Expr> {
    match a {
        sp::FunctionArg::Unnamed(sp::FunctionArgExpr::Expr(e)) => Ok(e),
        _ => unsupported("function argument"),
    }
}

fn lower_function(f: &sp::Function) -> DbResult<Expr> {
    let name = match f.name.0.as_slice() {
        [sp::ObjectNamePart::Identifier(i)] => ident(i),
        _ => return unsupported("qualified function name"),
    };
    let args = func_args(f)?;
    let agg = match name.as_str() {
        "count" => Some(AggFunc::Count),
        "sum" => Some(AggFunc::Sum),
        "min" => Some(AggFunc::Min),
        "max" => Some(AggFunc::Max),
        "avg" => Some(AggFunc::Avg),
        _ => None,
    };
    if let Some(func) = agg {
        let [a] = args else {
            return unsupported("aggregate must take exactly one argument");
        };
        let arg = match a {
            sp::FunctionArg::Unnamed(sp::FunctionArgExpr::Wildcard) if func == AggFunc::Count => None,
            sp::FunctionArg::Unnamed(sp::FunctionArgExpr::Expr(e)) => {
                let x = lower_expr(e)?;
                if contains_agg(&x) {
                    return unsupported("nested aggregate");
                }
                Some(Box::new(x))
            }
            _ => return unsupported("aggregate argument"),
        };
        return Ok(Expr::Aggregate { func, arg });
    }
    if name == "predict" {
        return lower_predict(args);
    }
    let (func, min, max) = match name.as_str() {
        "abs" => (ScalarFunc::Abs, 1, 1),
        "round" => (ScalarFunc::Round, 1, 2),
        "lower" => (ScalarFunc::Lower, 1, 1),
        "upper" => (ScalarFunc::Upper, 1, 1),
        "length" | "char_length" => (ScalarFunc::Length, 1, 1),
        "coalesce" => (ScalarFunc::Coalesce, 1, usize::MAX),
        _ => return unsupported(&format!("function {name}")),
    };
    if !(min..=max).contains(&args.len()) {
        return Err(DbError::Syntax(format!("wrong number of arguments for {name}: {}", args.len())));
    }
    let args = args.iter().map(|a| lower_expr(plain_arg(a)?)).collect::<DbResult<Vec<_>>>()?;
    Ok(Expr::Function { func, args })
}

/// `PREDICT(model, feature, ...)`; the model is an identifier or a string literal.
fn lower_predict(args: &[sp::FunctionArg]) -> DbResult<Expr> {
    let bad = || DbError::Syntax("PREDICT model must be an identifier or a string".into());
    let Some((m, feats)) = args.split_first() else {
        return Err(DbError::Syntax("PREDICT needs a model and at least one feature".into()));
    };
    if feats.is_empty() {
        return Err(DbError::Syntax("PREDICT needs at least one feature".into()));
    }
    let model = match plain_arg(m)? {
        sp::Expr::Identifier(i) => ident(i),
        sp::Expr::Value(v) => match &v.value {
            sp::Value::SingleQuotedString(s) => s.to_lowercase(),
            _ => return Err(bad()),
        },
        _ => return Err(bad()),
    };
    let args = feats.iter().map(|a| lower_expr(plain_arg(a)?)).collect::<DbResult<Vec<_>>>()?;
    if args.iter().any(|a| any_node(a, &|x| matches!(x, Expr::Predict { .. }))) {
        return unsupported("nested PREDICT");
    }
    Ok(Expr::Predict { model, args })
}

fn lower_expr(e: &sp::Expr) -> DbResult<Expr> {
    match e {
        sp::Expr::Function(f) => lower_function(f),
        sp::Expr::Identifier(i) => Ok(Expr::Column(ident(i))),
        sp::Expr::CompoundIdentifier(parts) => match parts.as_slice() {
            [t, c] => Ok(Expr::Column(format!("{}.{}", ident(t), ident(c)))),
            _ => unsupported("qualified column name"),
        },
        sp::Expr::In { expr, target: sp::InTarget::List(list), negated, global: false } => Ok(Expr::InList {
            expr: Box::new(lower_expr(expr)?),
            list: list.iter().map(lower_expr).collect::<DbResult<Vec<_>>>()?,
            negated: *negated,
        }),
        sp::Expr::In { .. } => unsupported("IN with a subquery or other target"),
        sp::Expr::Between { expr, negated, low, high } => Ok(Expr::Between {
            expr: Box::new(lower_expr(expr)?),
            low: Box::new(lower_expr(low)?),
            high: Box::new(lower_expr(high)?),
            negated: *negated,
        }),
        sp::Expr::Like { negated, any: false, expr, pattern, escape_char: None } => Ok(Expr::Like {
            expr: Box::new(lower_expr(expr)?),
            pattern: Box::new(lower_expr(pattern)?),
            negated: *negated,
        }),
        sp::Expr::Like { .. } => unsupported("LIKE ANY or ESCAPE"),
        sp::Expr::Cast { kind: sp::CastKind::Cast | sp::CastKind::DoubleColon, expr, data_type, format: None } => {
            Ok(Expr::Cast { expr: Box::new(lower_expr(expr)?), to: lower_type(data_type)? })
        }
        sp::Expr::Cast { .. } => unsupported("TRY_CAST, SAFE_CAST or CAST FORMAT"),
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
                B::StringConcat => BinaryOp::Concat,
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
            one("SELECT *, T.*, a AS X, 1 + 1 FROM t AS U WHERE a = 1"),
            Statement::Select(Select {
                distinct: false,
                from: Some(TableRef { name: "t".into(), alias: Some("u".into()) }),
                joins: vec![],
                projection: vec![
                    SelectItem::Wildcard,
                    SelectItem::QualifiedWildcard("t".into()),
                    SelectItem::Expr { expr: *col("a"), alias: Some("x".into()) },
                    SelectItem::Expr { expr: *bin(int(1), BinaryOp::Plus, int(1)), alias: None },
                ],
                filter: Some(*bin(col("a"), BinaryOp::Eq, int(1))),
                group_by: vec![],
                having: None,
                order_by: vec![],
                limit: None,
                offset: None,
            })
        );
        assert_eq!(
            one("SELECT 1"),
            Statement::Select(Select {
                distinct: false,
                from: None,
                joins: vec![],
                projection: vec![SelectItem::Expr { expr: *int(1), alias: None }],
                filter: None,
                group_by: vec![],
                having: None,
                order_by: vec![],
                limit: None,
                offset: None,
            })
        );
        assert_eq!(one("DELETE FROM t"), Statement::Delete { table: "t".into(), filter: None });
        assert_eq!(
            one("DELETE FROM t WHERE t.a <> 2"),
            Statement::Delete { table: "t".into(), filter: Some(*bin(col("t.a"), BinaryOp::NotEq, int(2))) }
        );
    }

    fn tref(name: &str, alias: Option<&str>) -> TableRef {
        TableRef { name: name.into(), alias: alias.map(Into::into) }
    }

    #[test]
    fn joins() {
        let s = sel("SELECT * FROM a x JOIN b AS y ON x.id = y.id LEFT OUTER JOIN c ON c.k = x.id CROSS JOIN d");
        assert_eq!(s.from, Some(tref("a", Some("x"))));
        assert_eq!(
            s.joins,
            vec![
                Join {
                    kind: JoinKind::Inner,
                    table: tref("b", Some("y")),
                    on: Some(*bin(col("x.id"), BinaryOp::Eq, col("y.id"))),
                },
                Join {
                    kind: JoinKind::Left,
                    table: tref("c", None),
                    on: Some(*bin(col("c.k"), BinaryOp::Eq, col("x.id"))),
                },
                Join { kind: JoinKind::Cross, table: tref("d", None), on: None },
            ]
        );
        let s = sel("SELECT * FROM a INNER JOIN b ON a.x = b.x");
        assert_eq!(s.joins[0].kind, JoinKind::Inner);
        let s = sel("SELECT * FROM a LEFT JOIN b ON a.x = b.x");
        assert_eq!(s.joins[0].kind, JoinKind::Left);
        // comma-separated tables are Cross joins, also mixed with explicit joins
        let s = sel("SELECT * FROM a, b p, c JOIN d ON c.x = d.x");
        assert_eq!(s.from, Some(tref("a", None)));
        assert_eq!(
            s.joins.iter().map(|j| (j.kind, j.table.clone())).collect::<Vec<_>>(),
            vec![
                (JoinKind::Cross, tref("b", Some("p"))),
                (JoinKind::Cross, tref("c", None)),
                (JoinKind::Inner, tref("d", None)),
            ]
        );
        is_syntax("SELECT * FROM a JOIN b");
        // aggregates are not allowed in ON
        is_syntax("SELECT * FROM a JOIN b ON count(*) > 1");
    }

    #[test]
    fn distinct_having_wildcards() {
        assert!(sel("SELECT DISTINCT a FROM t").distinct);
        assert!(!sel("SELECT ALL a FROM t").distinct);
        let s = sel("SELECT a FROM t GROUP BY a HAVING count(*) > 1 AND a < 3");
        let cnt = Box::new(Expr::Aggregate { func: AggFunc::Count, arg: None });
        assert_eq!(
            s.having,
            Some(*bin(bin(cnt, BinaryOp::Gt, int(1)), BinaryOp::And, bin(col("a"), BinaryOp::Lt, int(3))))
        );
        let s = sel("SELECT u.*, b.* FROM a AS u, b");
        assert_eq!(
            s.projection,
            vec![SelectItem::QualifiedWildcard("u".into()), SelectItem::QualifiedWildcard("b".into())]
        );
        let s = sel("SELECT avg(a), AVG(b + 1) FROM t");
        assert_eq!(
            s.projection[0],
            SelectItem::Expr { expr: Expr::Aggregate { func: AggFunc::Avg, arg: Some(col("a")) }, alias: None }
        );
    }

    #[test]
    fn in_between_like() {
        let f = |sql: &str| sel(sql).filter.unwrap();
        assert_eq!(
            f("SELECT 1 FROM t WHERE a IN (1, 2)"),
            Expr::InList { expr: col("a"), list: vec![*int(1), *int(2)], negated: false }
        );
        assert_eq!(
            f("SELECT 1 FROM t WHERE a NOT IN (1)"),
            Expr::InList { expr: col("a"), list: vec![*int(1)], negated: true }
        );
        assert_eq!(
            f("SELECT 1 FROM t WHERE a BETWEEN 1 AND 3 AND b"),
            *bin(
                Box::new(Expr::Between { expr: col("a"), low: int(1), high: int(3), negated: false }),
                BinaryOp::And,
                col("b")
            )
        );
        assert_eq!(
            f("SELECT 1 FROM t WHERE a NOT BETWEEN 1 AND 3"),
            Expr::Between { expr: col("a"), low: int(1), high: int(3), negated: true }
        );
        let pat = Box::new(Expr::Literal(Value::Text("x%".into())));
        assert_eq!(
            f("SELECT 1 FROM t WHERE a LIKE 'x%'"),
            Expr::Like { expr: col("a"), pattern: pat.clone(), negated: false }
        );
        assert_eq!(
            f("SELECT 1 FROM t WHERE a NOT LIKE 'x%'"),
            Expr::Like { expr: col("a"), pattern: pat, negated: true }
        );
    }

    #[test]
    fn concat_cast_functions() {
        let f = |sql: &str| sel(sql).filter.unwrap();
        assert_eq!(f("SELECT 1 FROM t WHERE a || b = 'x'").clone(), {
            let l = bin(col("a"), BinaryOp::Concat, col("b"));
            *bin(l, BinaryOp::Eq, Box::new(Expr::Literal(Value::Text("x".into()))))
        });
        let cast = |to| Expr::Cast { expr: col("a"), to };
        assert_eq!(f("SELECT 1 FROM t WHERE CAST(a AS BIGINT)"), cast(DataType::Int));
        assert_eq!(f("SELECT 1 FROM t WHERE a::text"), cast(DataType::Text));
        assert_eq!(f("SELECT 1 FROM t WHERE a::DOUBLE PRECISION"), cast(DataType::Float));
        let func = |func, args: Vec<Expr>| Expr::Function { func, args };
        assert_eq!(f("SELECT 1 FROM t WHERE ABS(a)"), func(ScalarFunc::Abs, vec![*col("a")]));
        assert_eq!(f("SELECT 1 FROM t WHERE round(a)"), func(ScalarFunc::Round, vec![*col("a")]));
        assert_eq!(f("SELECT 1 FROM t WHERE ROUND(a, 2)"), func(ScalarFunc::Round, vec![*col("a"), *int(2)]));
        assert_eq!(f("SELECT 1 FROM t WHERE Lower(a)"), func(ScalarFunc::Lower, vec![*col("a")]));
        assert_eq!(f("SELECT 1 FROM t WHERE UPPER(a)"), func(ScalarFunc::Upper, vec![*col("a")]));
        assert_eq!(f("SELECT 1 FROM t WHERE LENGTH(a)"), func(ScalarFunc::Length, vec![*col("a")]));
        assert_eq!(f("SELECT 1 FROM t WHERE char_length(a)"), func(ScalarFunc::Length, vec![*col("a")]));
        assert_eq!(
            f("SELECT 1 FROM t WHERE COALESCE(a, b, 1)"),
            func(ScalarFunc::Coalesce, vec![*col("a"), *col("b"), *int(1)])
        );
        assert_eq!(f("SELECT 1 FROM t WHERE COALESCE(a)"), func(ScalarFunc::Coalesce, vec![*col("a")]));
        // aggregates may sit inside scalar functions in the select list
        let s = sel("SELECT round(avg(a), 1) FROM t");
        assert!(matches!(&s.projection[0], SelectItem::Expr { expr: Expr::Function { .. }, .. }));
        for sql in [
            "SELECT ABS() FROM t",
            "SELECT ABS(a, b) FROM t",
            "SELECT ROUND() FROM t",
            "SELECT ROUND(a, 1, 2) FROM t",
            "SELECT COALESCE() FROM t",
            "SELECT LOWER(a, b) FROM t",
            "SELECT UPPER() FROM t",
            "SELECT LENGTH(a, b) FROM t",
        ] {
            is_syntax(sql);
        }
        is_syntax("SELECT 1 FROM t WHERE abs(count(*)) > 1");
        is_unsupported("SELECT nope(a) FROM t");
        is_unsupported("SELECT TRY_CAST(a AS INT) FROM t");
    }

    #[test]
    fn floats() {
        let Statement::Insert { rows, .. } = one("INSERT INTO t VALUES (1.5, -2.25, 1e3, 2.5E-1, 7, -.5)") else {
            panic!()
        };
        assert_eq!(
            rows[0],
            vec![
                Expr::Literal(Value::Float(1.5)),
                Expr::Literal(Value::Float(-2.25)),
                Expr::Literal(Value::Float(1000.0)),
                Expr::Literal(Value::Float(0.25)),
                Expr::Literal(Value::Int(7)),
                Expr::Literal(Value::Float(-0.5)),
            ]
        );
        is_syntax("SELECT 1e999");
        let s = one("CREATE TABLE t (a DOUBLE, b DOUBLE PRECISION, c FLOAT, d FLOAT4, e FLOAT8, f REAL, g DECIMAL(10, 2), h NUMERIC, i NUMERIC(5))");
        let Statement::CreateTable { columns, .. } = s else { panic!() };
        assert_eq!(columns.len(), 9);
        assert!(columns.iter().all(|c| c.data_type == DataType::Float));
    }

    #[test]
    fn predict() {
        let s = sel("SELECT PREDICT(Churn, a, b + 1), predict('M2', a) FROM t");
        assert_eq!(
            s.projection,
            vec![
                SelectItem::Expr {
                    expr: Expr::Predict {
                        model: "churn".into(),
                        args: vec![*col("a"), *bin(col("b"), BinaryOp::Plus, int(1))],
                    },
                    alias: None
                },
                SelectItem::Expr { expr: Expr::Predict { model: "m2".into(), args: vec![*col("a")] }, alias: None },
            ]
        );
        assert!(matches!(sel("SELECT a FROM t WHERE PREDICT(m, a) > 1").filter, Some(_)));
        is_syntax("SELECT PREDICT(m) FROM t");
        is_syntax("SELECT PREDICT() FROM t");
        is_syntax("SELECT PREDICT(1, a) FROM t");
        is_unsupported("SELECT PREDICT(m, PREDICT(n, a)) FROM t");
        is_unsupported("SELECT PREDICT(m, 1 + PREDICT(n, a)) FROM t");
    }

    #[test]
    fn drop_and_index() {
        assert_eq!(one("DROP TABLE T"), Statement::DropTable { name: "t".into(), if_exists: false });
        assert_eq!(one("DROP TABLE IF EXISTS t"), Statement::DropTable { name: "t".into(), if_exists: true });
        assert_eq!(one("DROP INDEX Ix"), Statement::DropIndex { name: "ix".into(), if_exists: false });
        assert_eq!(one("DROP INDEX IF EXISTS ix"), Statement::DropIndex { name: "ix".into(), if_exists: true });
        assert_eq!(
            one("CREATE INDEX Ix ON T (A)"),
            Statement::CreateIndex {
                name: "ix".into(),
                table: "t".into(),
                column: "a".into(),
                if_not_exists: false
            }
        );
        assert_eq!(
            one("CREATE INDEX IF NOT EXISTS ix ON t (a)"),
            Statement::CreateIndex {
                name: "ix".into(),
                table: "t".into(),
                column: "a".into(),
                if_not_exists: true
            }
        );
        is_syntax("CREATE INDEX ON t (a)");
        for sql in [
            "DROP TABLE a, b",
            "DROP TABLE t CASCADE",
            "DROP INDEX a, b",
            "DROP VIEW v",
            "DROP SCHEMA s",
            "CREATE UNIQUE INDEX ix ON t (a)",
            "CREATE INDEX ix ON t USING hash (a)",
            "CREATE INDEX ix ON t (a) WHERE a > 1",
            "CREATE INDEX ix ON t (a) INCLUDE (b)",
            "CREATE INDEX ix ON t (a, b)",
            "CREATE INDEX ix ON t (a + 1)",
            "CREATE INDEX ix ON t (a DESC)",
        ] {
            is_unsupported(sql);
        }
    }

    #[test]
    fn train_model() {
        assert_eq!(
            one("TRAIN MODEL m USING linear FROM t FEATURES (a)"),
            Statement::TrainModel {
                name: "m".into(),
                algorithm: "linear".into(),
                table: "t".into(),
                features: vec!["a".into()],
                target: None,
                filter: None,
                options: vec![],
            }
        );
        assert_eq!(
            one("train model Churn using KMeans from Users features (A, b) target Y where a > 1 and (b < 2) with (k = 3, lr = -0.5, name = 'x', fast = TRUE, slow = false, e = 1e2)"),
            Statement::TrainModel {
                name: "churn".into(),
                algorithm: "kmeans".into(),
                table: "users".into(),
                features: vec!["a".into(), "b".into()],
                target: Some("y".into()),
                filter: Some(*bin(
                    bin(col("a"), BinaryOp::Gt, int(1)),
                    BinaryOp::And,
                    bin(col("b"), BinaryOp::Lt, int(2))
                )),
                options: vec![
                    ("k".into(), Value::Int(3)),
                    ("lr".into(), Value::Float(-0.5)),
                    ("name".into(), Value::Text("x".into())),
                    ("fast".into(), Value::Bool(true)),
                    ("slow".into(), Value::Bool(false)),
                    ("e".into(), Value::Float(100.0)),
                ],
            }
        );
        // target + with, no where; where + no with; with-like text inside the filter
        let Statement::TrainModel { target, filter, options, .. } =
            one("TRAIN MODEL m USING a FROM t FEATURES (x, y) TARGET z WITH (k = -2)")
        else {
            panic!()
        };
        assert_eq!((target, filter, options), (Some("z".into()), None, vec![("k".into(), Value::Int(-2))]));
        let Statement::TrainModel { filter, options, .. } =
            one("TRAIN MODEL m USING a FROM t FEATURES (x) WHERE name = 'with (' OR x IN (1, 2)")
        else {
            panic!()
        };
        assert!(filter.is_some() && options.is_empty());
        for sql in [
            "TRAIN MODEL m USING a FROM t",
            "TRAIN MODEL m USING a FROM t FEATURES ()",
            "TRAIN MODEL m USING a FROM t FEATURES (x",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH (k)",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH (k = )",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH (k = abc)",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH ()",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH (k = - 'x')",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH (k = 1e999)",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WITH (k = 'unterminated)",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WHERE",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WHERE a >",
            "TRAIN MODEL m USING a FROM t FEATURES (x) WHERE count(*) > 1",
            "TRAIN MODEL m USING a FROM t FEATURES (x) extra",
            "TRAIN MODEL m FROM t FEATURES (x)",
            "TRAIN MODEL",
            "TRAIN MODEL m USING a FROM t TARGET y FEATURES (x)",
        ] {
            is_syntax(sql);
        }
    }

    #[test]
    fn drop_model_and_vacuum() {
        assert_eq!(one("drop model M"), Statement::DropModel { name: "m".into(), if_exists: false });
        assert_eq!(one("DROP MODEL IF EXISTS m"), Statement::DropModel { name: "m".into(), if_exists: true });
        assert_eq!(one("VACUUM"), Statement::Vacuum);
        assert_eq!(one("vacuum;"), Statement::Vacuum);
        is_unsupported("VACUUM t");
        is_unsupported("VACUUM FULL");
        is_syntax("DROP MODEL");
        is_syntax("DROP MODEL IF m");
        is_syntax("DROP MODEL a b");
    }

    #[test]
    fn statement_splitting() {
        // `;` inside a string does not split
        let v = parse("INSERT INTO t VALUES ('a;b', 'it''s;'); SELECT 1").unwrap();
        assert_eq!(v.len(), 2);
        let Statement::Insert { rows, .. } = &v[0] else { panic!() };
        assert_eq!(
            rows[0],
            vec![Expr::Literal(Value::Text("a;b".into())), Expr::Literal(Value::Text("it's;".into()))]
        );
        // custom and normal statements keep their order; empty pieces are skipped
        let v = parse(" ; VACUUM; SELECT 1;; DROP MODEL m ;\n TRAIN MODEL m USING a FROM t FEATURES (x);DELETE FROM t; ").unwrap();
        assert!(matches!(
            v.as_slice(),
            [
                Statement::Vacuum,
                Statement::Select(_),
                Statement::DropModel { .. },
                Statement::TrainModel { .. },
                Statement::Delete { .. }
            ]
        ));
        // a ';' in a TRAIN MODEL string option stays inside it
        let Statement::TrainModel { options, .. } =
            one("TRAIN MODEL m USING a FROM t FEATURES (x) WITH (s = 'a;b')")
        else {
            panic!()
        };
        assert_eq!(options, vec![("s".into(), Value::Text("a;b".into()))]);
        is_syntax(";");
        is_syntax("  ;  ; ");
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
            "CREATE TABLE t (a DATE)",
            "CREATE TABLE t AS SELECT 1",
            "CREATE TABLE s.t (a INT)",
            "INSERT INTO t SELECT 1",
            "INSERT INTO t VALUES (1) RETURNING a",
            "INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING",
            "SELECT * FROM (SELECT 1) x",
            "SELECT * FROM a RIGHT JOIN b ON a.x = b.x",
            "SELECT * FROM a FULL OUTER JOIN b ON a.x = b.x",
            "SELECT * FROM a NATURAL JOIN b",
            "SELECT * FROM a JOIN b USING (x)",
            "SELECT * FROM a JOIN (SELECT 1) b ON a.x = b.x",
            "SELECT * FROM a, LATERAL (SELECT 1) b",
            "SELECT * FROM a x (c1, c2)",
            "SELECT DISTINCT ON (a) a FROM t",
            "SELECT a FROM t WHERE a IN (SELECT 1)",
            "SELECT a ILIKE 'x' FROM t",
            "SELECT a LIKE 'x' ESCAPE '!' FROM t",
            "SELECT a SIMILAR TO 'x' FROM t",
            "SELECT TRY_CAST(a AS INT) FROM t",
            "SELECT CAST(a AS DATE) FROM t",
            "DELETE FROM t USING u WHERE 1 = 1",
            "SELECT a FROM t GROUP BY ALL",
            "SELECT a FROM t GROUP BY ROLLUP (a)",
            "SELECT a FROM t LIMIT 1, 2",
            "SELECT a FROM t FETCH FIRST 1 ROWS ONLY",
            "INSERT INTO t VALUES (1) LIMIT 1",
            "INSERT INTO t VALUES (1) ORDER BY 1",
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
            "SELECT a FROM s.t",
            "SELECT a.b.c FROM t",
            "VACUUM t",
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
