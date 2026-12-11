# Query engine

How SQL text becomes rows. The path is:

```
SQL text
  -> sqlparser-rs (GenericDialect)           rustdb-server/src/sql/parser/parser.rs
  -> RustDB AST (Statement, Select, Expr)    rustdb-server/src/sql/parser/ast.rs
  -> planner + executor in Inner::select     rustdb-server/src/executor/engine.rs
  -> volcano operators                       rustdb-server/src/executor/operators/*
  -> QueryResult { columns, rows, rows_affected }
```

There is no separate logical or physical plan layer. The planner is the body of
`Inner::select` in `executor/engine.rs`: it builds the operator tree directly from the
`Select` AST. See `optimizer.md` for the choices it makes and `docs/adr/0001-volcano-model.md`
for why operators are iterators.

## Parsing

`parse(sql)` (`sql/parser/parser.rs`) splits the text on `;` outside single-quoted strings and
handles each piece:

- `TRAIN MODEL ...`, `DROP MODEL ...` and `VACUUM` are not known to sqlparser. They are
  detected by their first words and parsed by a small hand-written tokenizer.
- Everything else goes to `sqlparser::parser::Parser::parse_sql` with `GenericDialect`, and the
  sqlparser tree is lowered into RustDB's own `Statement` type.

Lowering rejects anything outside the supported subset with `DbError::Unsupported`
(HTTP 400, code `UNSUPPORTED`). Text sqlparser cannot parse is `SYNTAX_ERROR`. All identifiers
are lower-cased, so names are case-insensitive. An empty request is a syntax error.

## Execution entry points

`Database::execute` (`executor/engine.rs`) parses the request, then runs every statement as one
transaction under snapshot isolation. Each statement takes the database mutex separately, so
statements from different transactions interleave. `execute_in` runs statements inside an
explicit transaction (see `networking.md`). `VACUUM` must be the only statement in its request
and cannot run in an explicit transaction.

## The SELECT pipeline

`Inner::select` does, in order:

1. Resolve every table in FROM and JOIN against the catalog. Columns are qualified as
   `alias.col` (or `table.col`). Reusing a name is a syntax error.
2. Build the schema after each join step and check the ON conditions.
3. Expand `*` and `t.*`, name the output columns, and rewrite `PREDICT(...)` calls into hidden
   `#predN` columns.
4. Check that every column reference resolves (unknown: `COLUMN_NOT_FOUND`, ambiguous: syntax
   error).
5. If there is GROUP BY, HAVING or an aggregate anywhere, rewrite the select list, ORDER BY and
   HAVING to read `#grpN` / `#aggN` slots produced by the aggregate operator. A bare column that
   is neither grouped nor aggregated is rejected.
6. Build the operator tree:

```
 [SeqScan | IndexScan]            single table
 [SeqScan x N -> HashJoin | NestedLoopJoin ...]   joined tables, left to right
   -> MlPredict                   only if PREDICT is used
   -> Filter (WHERE)
   -> HashAggregate               only if aggregating
   -> Filter (HAVING)
   -> Sort -> Limit -> Projection            normal path
   -> Projection -> HashAggregate(all cols) -> Sort -> Limit      DISTINCT path
```

A SELECT without FROM reads a single empty row (`OneRow`), so `SELECT 1 + 1` works.
The result is fully collected into a `Vec` before it is returned; nothing streams to the client.

Notes on the DISTINCT path: duplicates are removed by a HashAggregate that groups on every
output column, and ORDER BY expressions must then appear in the select list.

`UPDATE`, `DELETE` and `TRAIN MODEL` do not use this pipeline. They call `scan_rows`
(visible rows matching the WHERE clause, via an index when one applies), and then write.
An UPDATE logs a delete of the old version and an insert of the new one.

## Operators

All operators implement `Operator::next() -> DbResult<Option<Row>>`
(`executor/operator.rs`).

| Operator | File | Behaviour |
|---|---|---|
| `SeqScan` | `operators/seq_scan.rs` | Reads one page at a time, yields tuples visible to the snapshot. |
| `IndexScan` | `operators/index_scan.rs` | Fetches a given list of rids, skips invisible ones. |
| `Filter` | `operators/filter.rs` | Keeps rows where the predicate is TRUE (NULL and FALSE drop). |
| `NestedLoopJoin` | `operators/nested_loop_join.rs` | Materialises the right side; INNER, LEFT, CROSS. |
| `HashJoin` | `operators/hash_join.rs` | Hash table on the right side; INNER and LEFT equi-joins. |
| `MlPredict` | `operators/ml_predict.rs` | Appends one inference result per `PREDICT` call to each row. |
| `HashAggregate` | `operators/aggregate.rs` | GROUP BY and aggregates; groups in first-seen order. Also used for DISTINCT. |
| `Sort` | `operators/sort.rs` | Materialises, stable sort, NULL placement per key. |
| `Limit` | `operators/limit.rs` | OFFSET then LIMIT; stops pulling once satisfied. |
| `Projection` | `operators/projection.rs` | Evaluates the select-list expressions. |

`Sort`, `HashAggregate` and the join build side hold their whole input in memory. There is no
spilling to disk.

## Expression semantics

`executor/expression.rs` evaluates expressions with SQL three-valued logic.

- Comparisons need matching types; Int and Float compare numerically. Mixed types such as
  Text vs Int are `TYPE_MISMATCH`. NULL on either side gives NULL.
- AND/OR/NOT use Kleene logic and need Bool or NULL operands.
- `+ - * / %` on two Ints is checked integer arithmetic (overflow is `TYPE_MISMATCH`,
  `/` truncates); if either side is Float the result is Float. Division by zero is an error.
- WHERE keeps only rows where the predicate is exactly TRUE.
- `||` concatenates Text only.
- Values have four types: Int (i64), Float (f64), Text, Bool; NULL is a value of any column.

## Supported SQL

One example per feature. Types in CREATE TABLE: INT/INTEGER/BIGINT/SMALLINT/TINYINT map to
Int; TEXT/VARCHAR/CHAR/STRING map to Text; BOOL/BOOLEAN to Bool; DOUBLE/FLOAT/REAL/DECIMAL/
NUMERIC map to Float.

```sql
CREATE TABLE IF NOT EXISTS t (id INT NOT NULL, name TEXT, score FLOAT, ok BOOL);
DROP TABLE IF EXISTS t;
CREATE INDEX IF NOT EXISTS t_id ON t (id);          -- one column, ordered index
DROP INDEX IF EXISTS t_id;
INSERT INTO t (id, name) VALUES (1, 'a'), (2, 'b'); -- multi-row; omitted columns are NULL
SELECT DISTINCT name FROM t;
SELECT id AS n, score * 2 FROM t WHERE id > 1 AND name LIKE 'a%';
SELECT * FROM t AS x JOIN u ON x.id = u.id;          -- INNER join
SELECT * FROM t LEFT JOIN u ON t.id = u.id;
SELECT * FROM t CROSS JOIN u;                        -- also: FROM t, u
SELECT name, count(*), avg(score) FROM t GROUP BY name HAVING count(*) > 1;
SELECT id FROM t ORDER BY score DESC NULLS LAST, 1 LIMIT 10 OFFSET 5;
SELECT id FROM t WHERE id IN (1, 2) OR id BETWEEN 5 AND 9 OR name IS NULL;
SELECT CAST(id AS TEXT), id::FLOAT, 'a' || name FROM t;
SELECT abs(id), round(score, 1), lower(name), upper(name), length(name),
       coalesce(name, '?') FROM t;
UPDATE t SET score = score + 1 WHERE id = 1;
DELETE FROM t WHERE id = 2;
TRAIN MODEL m USING linear_regression FROM t FEATURES (id) TARGET score;
SELECT PREDICT(m, id) FROM t;
DROP MODEL IF EXISTS m;
VACUUM;
```

Aggregates are COUNT (including `COUNT(*)`), SUM, AVG, MIN and MAX. COUNT never returns NULL;
the others return NULL when no non-NULL input exists. Without GROUP BY, an aggregate query
returns exactly one row even on empty input. `PRIMARY KEY` on a column only makes it NOT NULL:
there is no uniqueness check. `ORDER BY` accepts an output position (`ORDER BY 2`) or an alias.
`LIMIT` and `OFFSET` must be non-negative integer literals.

## Rejected as UNSUPPORTED

The parser returns `UNSUPPORTED` for valid SQL outside the subset, including:

- Subqueries, derived tables, `WITH`, `UNION`/`INTERSECT`/`EXCEPT`, `CASE`, window functions.
- `RIGHT`/`FULL`/`NATURAL` joins, `JOIN ... USING`, joins in UPDATE/DELETE.
- `DISTINCT ON`, `DISTINCT` inside an aggregate, nested aggregates, `GROUP BY ALL`.
- Functions other than the aggregates, `abs`, `round`, `lower`, `upper`, `length`/`char_length`,
  `coalesce` and `predict`.
- `ALTER TABLE`, views, schemas, `CREATE TABLE ... AS SELECT`, table constraints, column
  options other than NULL / NOT NULL / PRIMARY KEY (so no DEFAULT, UNIQUE or REFERENCES).
- `CREATE UNIQUE INDEX`, multi-column or expression indexes, `USING`, partial indexes.
- `INSERT ... SELECT`, `ON CONFLICT`, `RETURNING`, `LIMIT a, b`, `LIKE ... ESCAPE`.
- Qualified names beyond `table.column` (no `schema.table`); column types such as DATE or
  TIMESTAMP.
- `PREDICT` inside INSERT values, JOIN ... ON, or the WHERE clause of UPDATE, DELETE and
  TRAIN MODEL; nested `PREDICT`.
- Writes to system tables whose names start with `__`.

Semantic errors that are not "unsupported": `SELECT *` combined with GROUP BY or aggregates, an
ungrouped column beside an aggregate, aggregates in WHERE/ON/GROUP BY, and a JOIN without ON,
are `SYNTAX_ERROR`.
