use std::collections::BTreeMap;

use crate::error::{DbError, DbResult};
use crate::executor::value::Value;
use crate::ml::algorithms::{decision_tree, kmeans, linear_regression, logistic_regression, regression_metrics};
use crate::ml::model::{Algorithm, Model};

fn err(msg: impl Into<String>) -> DbError {
    DbError::Training(msg.into())
}

fn check_keys(options: &[(String, Value)], allowed: &[&str]) -> DbResult<()> {
    match options.iter().find(|(k, _)| !allowed.contains(&k.to_ascii_lowercase().as_str())) {
        Some((k, _)) => Err(err(format!("unknown option {k}"))),
        None => Ok(()),
    }
}

fn get<'a>(options: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    options.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
}

fn num(options: &[(String, Value)], key: &str, default: f64) -> DbResult<f64> {
    match get(options, key) {
        None => Ok(default),
        Some(Value::Int(i)) => Ok(*i as f64),
        Some(Value::Float(f)) if f.is_finite() => Ok(*f),
        Some(_) => Err(err(format!("option {key} must be a number"))),
    }
}

/// Integer option that must be at least `min`.
fn int(options: &[(String, Value)], key: &str, default: i64, min: i64) -> DbResult<i64> {
    match get(options, key) {
        None => Ok(default),
        Some(Value::Int(i)) if *i >= min => Ok(*i),
        Some(Value::Int(_)) => Err(err(format!("option {key} must be >= {min}"))),
        Some(_) => Err(err(format!("option {key} must be an integer"))),
    }
}

fn non_negative(options: &[(String, Value)], key: &str, default: f64) -> DbResult<f64> {
    let v = num(options, key, default)?;
    if v < 0.0 {
        return Err(err(format!("option {key} must be >= 0")));
    }
    Ok(v)
}

/// Trains `algo` on feature rows `x` (and target `y` unless k-means) and returns the model with
/// its training metrics.
pub fn train(
    algo: Algorithm,
    x: &[Vec<f64>],
    y: Option<&[f64]>,
    options: &[(String, Value)],
) -> DbResult<(Model, BTreeMap<String, f64>)> {
    if x.is_empty() {
        return Err(err("no training rows"));
    }
    match (algo.needs_target(), y) {
        (false, Some(_)) => return Err(err("kmeans takes no TARGET")),
        (true, None) => return Err(err(format!("{} needs a TARGET", algo.as_str()))),
        _ => {}
    }
    let p = x[0].len();
    if p == 0 {
        return Err(err("no features"));
    }
    if x.iter().any(|r| r.len() != p) {
        return Err(err("rows have differing feature counts"));
    }
    if x.iter().flatten().any(|v| !v.is_finite()) {
        return Err(err("features must be finite numbers"));
    }
    if let Some(y) = y {
        if y.len() != x.len() {
            return Err(err("target and feature row counts differ"));
        }
        if y.iter().any(|v| !v.is_finite()) {
            return Err(err("target must be finite numbers"));
        }
    }

    let (model, metrics) = match algo {
        Algorithm::LinearRegression => {
            check_keys(options, &["l2"])?;
            let y = y.unwrap_or_default();
            let m = linear_regression::fit(x, y, non_negative(options, "l2", 0.0)?)?;
            let pred: Vec<f64> = x.iter().map(|r| m.predict(r)).collect();
            (Model::Linear(m), regression_metrics(&pred, y))
        }
        Algorithm::LogisticRegression => {
            check_keys(options, &["learning_rate", "epochs", "l2"])?;
            let lr = num(options, "learning_rate", 0.1)?;
            if lr <= 0.0 {
                return Err(err("option learning_rate must be > 0"));
            }
            let epochs = int(options, "epochs", 500, 1)? as usize;
            let l2 = non_negative(options, "l2", 0.0)?;
            let y = y.unwrap_or_default();
            if y.iter().any(|v| *v != 0.0 && *v != 1.0) {
                return Err(err("logistic_regression target must be 0 or 1"));
            }
            let m = logistic_regression::fit(x, y, lr, epochs, l2);
            let n = x.len() as f64;
            let (mut hits, mut loss) = (0.0, 0.0);
            for (r, t) in x.iter().zip(y) {
                let pr = m.predict(r);
                if (pr >= 0.5) == (*t == 1.0) {
                    hits += 1.0;
                }
                let pc = pr.clamp(1e-15, 1.0 - 1e-15);
                loss -= if *t == 1.0 { pc.ln() } else { (1.0 - pc).ln() };
            }
            let metrics = BTreeMap::from([("accuracy".to_string(), hits / n), ("log_loss".to_string(), loss / n)]);
            (Model::Logistic(m), metrics)
        }
        Algorithm::KMeans => {
            check_keys(options, &["k", "max_iter", "seed"])?;
            let k = int(options, "k", 3, 1)? as usize;
            if k > x.len() {
                return Err(err(format!("k ({k}) exceeds the number of rows ({})", x.len())));
            }
            let max_iter = int(options, "max_iter", 100, 1)? as usize;
            let seed = int(options, "seed", 42, i64::MIN)?;
            let m = kmeans::fit(x, k, max_iter, seed);
            let metrics = BTreeMap::from([("inertia".to_string(), m.inertia(x))]);
            (Model::KMeans(m), metrics)
        }
        Algorithm::DecisionTree => {
            check_keys(options, &["max_depth", "min_samples_split"])?;
            let depth = int(options, "max_depth", 5, 0)? as usize;
            let min_split = int(options, "min_samples_split", 2, 2)? as usize;
            let y = y.unwrap_or_default();
            let m = decision_tree::fit(x, y, depth, min_split);
            let pred: Vec<f64> = x.iter().map(|r| m.predict(r)).collect();
            (Model::Tree(m), regression_metrics(&pred, y))
        }
    };
    if metrics.values().any(|v| !v.is_finite()) {
        return Err(err("training diverged; lower learning_rate"));
    }
    Ok((model, metrics))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt(k: &str, v: Value) -> Vec<(String, Value)> {
        vec![(k.to_string(), v)]
    }

    fn linear_data() -> (Vec<Vec<f64>>, Vec<f64>) {
        let x: Vec<Vec<f64>> = (0..50).map(|i| vec![(i % 7) as f64, (i % 5) as f64]).collect();
        let y = x.iter().map(|r| 3.0 * r[0] - 2.0 * r[1] + 5.0).collect();
        (x, y)
    }

    #[test]
    fn linear_reports_perfect_fit() {
        let (x, y) = linear_data();
        let (m, metrics) = train(Algorithm::LinearRegression, &x, Some(&y), &[]).unwrap();
        assert_eq!(m.algorithm(), Algorithm::LinearRegression);
        assert!(metrics["r2"] > 0.999999);
        assert!(metrics["rmse"] < 1e-6);
    }

    #[test]
    fn linear_collinear_errors_and_l2_fixes_it() {
        let x: Vec<Vec<f64>> = (0..20).map(|i| vec![i as f64, 2.0 * i as f64]).collect();
        let y: Vec<f64> = (0..20).map(|i| i as f64 + 1.0).collect();
        assert!(matches!(train(Algorithm::LinearRegression, &x, Some(&y), &[]), Err(DbError::Training(_))));
        assert!(train(Algorithm::LinearRegression, &x, Some(&y), &opt("l2", Value::Float(0.1))).is_ok());
    }

    #[test]
    fn logistic_separates_and_rejects_bad_labels() {
        let x: Vec<Vec<f64>> = (0..40).map(|i| vec![i as f64]).collect();
        let y: Vec<f64> = (0..40).map(|i| if i >= 20 { 1.0 } else { 0.0 }).collect();
        let (_, metrics) = train(Algorithm::LogisticRegression, &x, Some(&y), &[]).unwrap();
        assert!(metrics["accuracy"] >= 0.95);
        assert!(metrics["log_loss"].is_finite());
        let bad: Vec<f64> = (0..40).map(|i| (i % 3) as f64).collect();
        assert!(matches!(train(Algorithm::LogisticRegression, &x, Some(&bad), &[]), Err(DbError::Training(_))));
    }

    #[test]
    fn kmeans_clusters_and_validates_k() {
        let x: Vec<Vec<f64>> = vec![vec![0.0], vec![0.1], vec![0.2], vec![9.0], vec![9.1], vec![9.2]];
        let o = opt("k", Value::Int(2));
        let (m, metrics) = train(Algorithm::KMeans, &x, None, &o).unwrap();
        assert!(metrics["inertia"] < 0.5);
        assert_eq!(train(Algorithm::KMeans, &x, None, &o).unwrap().0, m);
        assert!(train(Algorithm::KMeans, &x, None, &opt("k", Value::Int(7))).is_err());
        assert!(train(Algorithm::KMeans, &x, Some(&[0.0; 6]), &o).is_err());
    }

    #[test]
    fn tree_fits_step_function() {
        let x: Vec<Vec<f64>> = (0..10).map(|i| vec![i as f64]).collect();
        let y: Vec<f64> = (0..10).map(|i| if i < 5 { 1.0 } else { 9.0 }).collect();
        let (m, metrics) = train(Algorithm::DecisionTree, &x, Some(&y), &opt("max_depth", Value::Int(1))).unwrap();
        assert!(metrics["r2"] > 0.999999);
        assert_eq!(m.n_features(), 1);
    }

    #[test]
    fn validates_inputs_and_options() {
        let (x, y) = linear_data();
        let t = |algo, x: &[Vec<f64>], y: Option<&[f64]>, o: &[(String, Value)]| train(algo, x, y, o);
        assert!(t(Algorithm::LinearRegression, &[], Some(&[]), &[]).is_err());
        assert!(t(Algorithm::LinearRegression, &x, None, &[]).is_err());
        assert!(t(Algorithm::LinearRegression, &x, Some(&y), &opt("bogus", Value::Int(1))).is_err());
        assert!(t(Algorithm::LinearRegression, &x, Some(&y), &opt("l2", Value::Text("a".into()))).is_err());
        assert!(t(Algorithm::LinearRegression, &x, Some(&y), &opt("l2", Value::Float(-1.0))).is_err());
        assert!(t(Algorithm::DecisionTree, &x, Some(&y), &opt("max_depth", Value::Float(2.0))).is_err());
        assert!(t(Algorithm::DecisionTree, &x, Some(&y[..3]), &[]).is_err());
    }
}
