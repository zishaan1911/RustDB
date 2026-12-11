# ML engine

RustDB can train small models from table data with SQL and run them inside queries. The code is
in `rustdb-server/src/ml/` and the glue is in `executor/engine.rs`. Everything is plain Rust,
with no external ML library.

## SQL syntax

```sql
TRAIN MODEL name USING algorithm FROM table
    FEATURES (col, col, ...)
    [TARGET col]
    [WHERE expr]
    [WITH (option = literal, ...)]

SELECT PREDICT(name, expr, expr, ...) FROM table;
DROP MODEL [IF EXISTS] name;
```

- These statements are parsed by hand (`parse_train` in `sql/parser/parser.rs`) because sqlparser
  does not know them. Keywords are case-insensitive, names are lower-cased.
- `algorithm` is one of `linear_regression`, `logistic_regression`, `kmeans`, `decision_tree`.
  Anything else is `TRAINING_ERROR: unknown algorithm`.
- `TARGET` is required by every algorithm except `kmeans`, which rejects it.
- `WHERE` is any ordinary predicate (it may use an index). It may not contain `PREDICT`.
- Option values are numbers (optionally negative), single-quoted strings, or `true`/`false`.
- Model names follow the same rule as table names: 1-63 letters, digits or underscores, not
  starting with `__`.
- `PREDICT(model, args...)` takes the model as an identifier or a quoted string, plus at least
  one feature expression. The number of features must match what the model was trained with
  (`TYPE_MISMATCH` otherwise). It may be used in SELECT, WHERE, GROUP BY, HAVING and ORDER BY of a
  SELECT, and in the SET expressions of UPDATE. It is not allowed in INSERT values, JOIN ... ON,
  or the WHERE clause of UPDATE/DELETE/TRAIN MODEL, and it cannot be nested.
- A missing model gives `MODEL_NOT_FOUND` (HTTP 404).

TRAIN MODEL returns a two-column result (`metric`, `value`), one row per metric. `rows_affected`
is the number of training rows used.

## How training data is gathered

`Inner::train` calls `scan_rows` on the source table (rows visible to the transaction's
snapshot, filtered by the optional WHERE). For each row it converts the feature columns, and the
target column if present, to `f64` with `inference::to_features`:

- Int, Float and Bool (as 0/1) are accepted.
- A Text value is an error (`TYPE_MISMATCH`).
- **A row with a NULL in any feature or in the target is skipped.** No error is raised, so the
  `rows` count reported by TRAIN MODEL is the number of rows actually used.

`trainer::train` (`ml/trainer.rs`) then validates the data: at least one row, equal feature
counts, all values finite. Option names are checked per algorithm and an unknown option is a
`TRAINING_ERROR`. If any resulting metric is not finite, training fails with "training diverged".

## Algorithms

All live in `ml/algorithms/`. Metrics are computed on the training data; there is no
train/test split.

| Algorithm | Target | Options (default) | Metrics |
|---|---|---|---|
| `linear_regression` | number | `l2` (0) | `r2`, `rmse` |
| `logistic_regression` | 0 or 1 | `learning_rate` (0.1), `epochs` (500), `l2` (0) | `accuracy`, `log_loss` |
| `kmeans` | none | `k` (3), `max_iter` (100), `seed` (42) | `inertia` |
| `decision_tree` | number | `max_depth` (5), `min_samples_split` (2) | `r2`, `rmse` |

**linear_regression** (`linear_regression.rs`): solves the normal equations
`(X^T X + l2*I) w = X^T y` with an unpenalised intercept, using Gaussian elimination with partial
pivoting. If the features are collinear the system is singular and training fails with
"features are collinear; try l2 > 0". `PREDICT` returns a Float.

**logistic_regression** (`logistic_regression.rs`): binary classifier trained by full-batch
gradient descent on log loss. Features are standardised using the training mean and standard
deviation (stored in the model; a constant column uses a deviation of 1). The target must be
exactly 0 or 1. `learning_rate` must be > 0 and `epochs` >= 1. `accuracy` uses a 0.5 threshold.
`PREDICT` returns the probability of class 1 as a Float, not the class.

**kmeans** (`kmeans.rs`): k-means++ initialisation followed by Lloyd iterations, using a small
xorshift generator seeded from `seed`, so the same data and options give the same clusters.
`k` must be at least 1 and at most the number of rows. `inertia` is the sum of squared distances
to the nearest centroid. `PREDICT` returns the centroid index as an Int.

**decision_tree** (`decision_tree.rs`): a regression tree. Each split maximises variance
reduction, thresholds are midpoints between distinct sorted values, and leaves predict the mean
of their rows. It stops at `max_depth` or when a node has fewer than `min_samples_split` rows or
no split improves the fit. There is no classification mode: for class labels it fits the numeric
target. `PREDICT` returns a Float.

`r2` is `1 - SS_res / SS_tot`; for a constant target it is 1 for a perfect fit and 0 otherwise.

## Inference

`PREDICT` is planned, not evaluated as an ordinary expression. `rewrite_predicts` replaces each
distinct call with a hidden `#predN` column. The model is loaded once per query by `load_model`,
and `MlPredict` (`executor/operators/ml_predict.rs`) evaluates the argument expressions for each
input row and appends the result. If any feature value is NULL the prediction is NULL. A Text
feature is `TYPE_MISMATCH`.

## Storage in `__models`

Models are rows in the system table `__models`, created at startup by `ensure_models_table`:

| Column | Type | Content |
|---|---|---|
| `name` | Text | model name |
| `algorithm` | Text | e.g. `linear_regression` |
| `source_table` | Text | table trained from |
| `features` | Text | JSON array of column names |
| `target` | Text, nullable | target column |
| `rows` | Int | training rows used |
| `metrics` | Text | JSON object of metrics |
| `model` | Text | the model parameters as JSON (`ml/serialization.rs`) |

Consequences:

- Models go through the normal write path: they are WAL-logged, versioned by MVCC, and committed
  or rolled back with the surrounding transaction. Retraining an existing name deletes the old
  row and inserts the new one in the same transaction.
- `__models` is hidden from `GET /tables` and cannot be written with INSERT/UPDATE/DELETE or
  dropped (names starting with `__` are reserved). It can be read with SELECT.
- A model is one row, and a row must fit in one 8 KiB page. If the serialised model is too big
  (typically a deep decision tree or kmeans with many centroids), TRAIN MODEL fails with
  `TRAINING_ERROR: model is too large to store`; lower `max_depth` or `k`.
- On load, `serialization::decode` validates tree structure so a corrupt row cannot loop or
  index out of bounds; a bad row is a `STORAGE_ERROR`.
- Models are not retrained when the source table changes.

## `GET /models`

Returns `{"models": [...]}` sorted by name, built from a fresh snapshot of `__models`. Each entry
has `name`, `algorithm`, `table`, `features`, `target` (null for kmeans), `rows` and `metrics`.
The serialised parameters are not included. Any role may call it. The CLI shows the list with
`\dm` and the client crate has `Client::models()`.

## Not implemented

Train/test splits or cross-validation, feature scaling for the regressions, categorical or text
features, multi-class classification, model versioning, incremental training, and automatic
retraining.
