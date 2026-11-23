use std::collections::BTreeMap;

pub mod decision_tree;
pub mod kmeans;
pub mod linear_regression;
pub mod logistic_regression;

/// `r2` and `rmse` shared by the regression-style models.
pub(crate) fn regression_metrics(pred: &[f64], y: &[f64]) -> BTreeMap<String, f64> {
    let n = y.len() as f64;
    let mean = y.iter().sum::<f64>() / n;
    let ss_res: f64 = pred.iter().zip(y).map(|(p, t)| (t - p).powi(2)).sum();
    let ss_tot: f64 = y.iter().map(|t| (t - mean).powi(2)).sum();
    // A constant target has no variance to explain: perfect fit counts as 1, anything else 0.
    let r2 = if ss_tot == 0.0 {
        if ss_res == 0.0 { 1.0 } else { 0.0 }
    } else {
        1.0 - ss_res / ss_tot
    };
    BTreeMap::from([("r2".to_string(), r2), ("rmse".to_string(), (ss_res / n).sqrt())])
}
