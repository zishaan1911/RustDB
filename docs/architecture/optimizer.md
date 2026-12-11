# Optimizer

**There is no cost-based optimizer.** RustDB keeps no table statistics, no histograms and no
cardinality estimates, and it does not enumerate or compare alternative plans. There are also
no separate logical and physical plan layers: `Inner::select` in
`rustdb-server/src/executor/engine.rs` turns the `Select` AST straight into an operator tree
(see `query-engine.md`).

What exists is a handful of fixed, rule-based choices. Each is described below with its limits.

## 1. Index selection from WHERE conjuncts

Function: `Inner::index_rids` in `executor/engine.rs`. It is used by single-table SELECT and by
the row scan behind UPDATE, DELETE and TRAIN MODEL.

Rules:

1. Split the WHERE expression into conjuncts at top-level `AND`.
2. A conjunct is usable if it is one of:
   - `column <op> literal` or `literal <op> column`, with `<op>` one of `=`, `<`, `<=`, `>`,
     `>=` (a literal on the left flips the operator), or
   - `column BETWEEN literal AND literal` (not negated).
3. The literal must not be NULL, and the column must have an ordered index
   (`CREATE INDEX name ON t (col)`).
4. Each usable conjunct turns into a range lookup on the in-memory `OrderedIndex`
   (`rustdb-server/src/index/mod.rs`), which returns candidate row ids.
5. If several conjuncts qualify, an equality lookup wins over a range. Among ranges, the first
   one found is kept. Candidate lists are never intersected.

The plan then uses `IndexScan` instead of `SeqScan`. The full WHERE clause is still evaluated by
a `Filter` on every fetched row (the predicate re-check), and `IndexScan` skips tuples not
visible to the snapshot, because the index is built from every tuple physically present.

Limits:

- Single table only. A SELECT with any JOIN always uses `SeqScan` on every input.
- Only `AND` of simple comparisons. `OR`, `IN`, `LIKE`, `NOT BETWEEN`, `<>`, expressions on the
  column (`id + 1 = 5`) and column-to-column comparisons never use an index.
- One index per query: no index intersection or union, no index-only scans, no use of an index
  to satisfy ORDER BY or GROUP BY.
- Single-column indexes only. They are not unique; NULL keys are not indexed.
- The choice is made without looking at selectivity. An index on a column where the predicate
  matches most rows is still used, which can be slower than a scan.
- Indexes are in memory and rebuilt from the tables at startup and after VACUUM, so they cost
  startup time and RAM proportional to table size.
- Int and Float keys compare through `f64`, which is imprecise above 2^53 (noted in
  `index/mod.rs`); the re-check filter keeps results correct.

## 2. Hash join vs nested loop

Chosen per join step in `Inner::select` using `split_equi`:

- For `INNER` and `LEFT` joins, the ON condition is split at `AND`. Each conjunct of the form
  `colA = colB`, where one column belongs to the left input (all tables joined so far) and the
  other to the table being joined, becomes a hash key pair. Everything else becomes a
  residual predicate evaluated on the combined row.
- If at least one key pair exists, the step is a `HashJoin`: the right side is read into a
  hash table, then the left side probes it. Keys are canonicalised so `2` and `2.0` match,
  and a NULL key never matches.
- Otherwise (no equality between the two sides, or `CROSS JOIN`) it is a `NestedLoopJoin`.

Limits:

- Joins run in the order written. There is no join reordering, and the right input is always
  the one that is hashed or materialised, whatever its size.
- Every joined table is first read completely into memory with a `SeqScan`, even if the WHERE
  clause could filter it. WHERE is applied after all joins, not pushed below them.
- Only `col = col` is a hash key. `a.x = b.y + 1` falls back to a nested loop.

## 3. Aggregate rewriting

When a query has GROUP BY, HAVING or any aggregate, `rewrite_grouped` replaces expressions above
the aggregate operator:

- an expression equal to a GROUP BY expression becomes `#grpN`;
- an aggregate call becomes `#aggN`, deduplicated so `count(*)` used in SELECT and HAVING is
  computed once;
- any other column reference is an error (it must be grouped or aggregated).

`HashAggregate` then outputs `[group values..., aggregate values...]`, and HAVING, ORDER BY
and the projection are evaluated against those slots. Matching is structural equality of the
AST, so `GROUP BY a + 1` matches `SELECT a + 1` but not `SELECT 1 + a`.

`PREDICT` calls get the same treatment: each distinct `PREDICT(model, args)` is computed once per
input row by `MlPredict` into a `#predN` column, then referenced by WHERE, SELECT, GROUP BY,
HAVING and ORDER BY.

DISTINCT is also rewritten into an aggregate: project, then `HashAggregate` grouping on every
output column.

## 4. Predicate re-check

Whenever rows come from an index, the original WHERE clause is applied again by `Filter`. For
UPDATE, DELETE and the replacement of a model's row (TRAIN MODEL, DROP MODEL), `scan_rows`
additionally runs `check_delete` on each matched row, which raises `WRITE_CONFLICT` if another
transaction already changed it. Pure reads (SELECT, gathering training data, loading a model for
PREDICT) never conflict.

## 5. Other fixed behaviour

- ORDER BY is a full in-memory stable sort. There is no top-N heap for `ORDER BY ... LIMIT`.
  LIMIT/OFFSET is applied after the sort, before the projection (normal path).
- With no ORDER BY, row order is storage order for a scan and index order for an index scan.
  Do not rely on it.
- The planner never reorders, merges or drops predicates, does no constant folding beyond what
  the parser does for negative number literals, and does not simplify expressions.

## What would be needed for a real optimizer

Statistics (row counts, distinct counts, histograms), a cost model, a plan representation
separate from the AST, join reordering, predicate pushdown, and an index choice based on
estimated selectivity. None of this is implemented.
