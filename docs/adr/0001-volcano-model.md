# ADR 0001: Volcano-style iterator operators

## Status

Accepted

## Context

RustDB needs an executor for a small SQL subset: scans, filters, joins, aggregation, sorting,
limits, projection and ML inference. The team is small and the engine is meant to be read and
modified by contributors, so the executor has to be easy to understand and to extend with a new
operator without touching the others.

Constraints that shaped the choice:

- Storage is a heap of 8 KiB slotted pages behind a page cache. Scans need `&mut` access to the
  heap file, and the whole database sits behind one mutex, so there is no intra-query
  parallelism to design for.
- Rows carry an MVCC header and are filtered by snapshot visibility at the scan, so every
  operator above a scan sees only visible rows.
- LIMIT should stop work early where possible.
- There is no statistics or cost model (see `docs/architecture/optimizer.md`), so the executor
  does not need to switch strategies at runtime.

## Decision

Every physical operator implements one trait (`rustdb-server/src/executor/operator.rs`):

```rust
pub trait Operator {
    fn next(&mut self) -> DbResult<Option<Row>>;
}
```

Each call pulls one row from the operator's children and returns it, or `None` when exhausted
(the Volcano / iterator model). Operators live in `executor/operators/`: `SeqScan`, `IndexScan`,
`Filter`, `Projection`, `NestedLoopJoin`, `HashJoin`, `HashAggregate`, `Sort`, `Limit` and
`MlPredict`. `Inner::select` in `executor/engine.rs` composes them as `Box<dyn Operator>` and
drains the root into a `Vec`.

Operators that need all their input first (`Sort`, `HashAggregate`, the build side of the joins)
materialise it on the first `next` call. Streaming operators (scans, `Filter`, `Projection`,
`Limit`) hold one row or one page at a time. Rows are passed as `Row { rid, header, values }`, so
UPDATE and DELETE can learn the physical location of a row from the same scan.

There is no separate logical or physical plan type: the planner builds the operator tree
directly from the parsed `Select`.

## Consequences

Good:

- Each operator is a small file with its own unit tests using a mock child.
- New operators, such as `Sort`, `Limit`, `HashAggregate` and `MlPredict`, were added without
  changing existing ones; the planner is the only place that knows the shape of the tree.
- `Limit` stops pulling from its child once satisfied, so `LIMIT` without ORDER BY does not scan
  the whole table.
- Memory use is bounded by the pipeline-breaking operators, not by table size, for plain scans.
- Errors propagate through `DbResult` on every `next`, so a type error mid-query aborts the
  statement cleanly.

Bad:

- One virtual call and one `Row` (with a `Vec<Value>`) per row per operator. This is slower than
  vectorised or compiled execution on large scans.
- Evaluation is interpretive: expressions are walked as an AST for every row.
- No intra-query parallelism, and `Sort`, `HashAggregate` and joins hold their input in memory
  with no spill to disk.
- Because operators borrow the heap mutably, joined inputs are read fully up front (also needed
  for self-joins) instead of being pipelined.

## Alternatives considered

- **Materialise each operator's whole output (a Vec of rows per step).** Simplest, but it makes
  every query pay full memory and latency for every stage, and LIMIT would not short-circuit.
- **Vectorised (batch) execution.** Better throughput, but it complicates every operator and
  expression evaluator, and the single-mutex engine cannot use the parallelism it enables.
- **Push-based or compiled pipelines.** Faster again, with a much larger implementation and
  debugging cost than this project can carry.
- **Separate logical and physical plans with a rewriter.** The scaffold sketched such layers;
  they were not built. With no cost model there is nothing for a plan-selection step to decide,
  and the few rule-based choices fit in the planner function.
