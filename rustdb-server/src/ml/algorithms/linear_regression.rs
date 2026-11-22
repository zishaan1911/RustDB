use serde::{Deserialize, Serialize};

use crate::error::{DbError, DbResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearModel {
    pub weights: Vec<f64>,
    pub intercept: f64,
}

impl LinearModel {
    pub fn predict(&self, x: &[f64]) -> f64 {
        self.intercept + self.weights.iter().zip(x).map(|(w, v)| w * v).sum::<f64>()
    }
}

/// Normal equations `(X^T X + l2 I) w = X^T y` with an unregularised intercept (last column).
pub fn fit(x: &[Vec<f64>], y: &[f64], l2: f64) -> DbResult<LinearModel> {
    let p = x[0].len();
    let d = p + 1;
    let mut a = vec![vec![0.0; d]; d];
    let mut b = vec![0.0; d];
    for (row, t) in x.iter().zip(y) {
        let xa = row.iter().copied().chain(std::iter::once(1.0)).collect::<Vec<_>>();
        for i in 0..d {
            b[i] += xa[i] * t;
            for j in 0..d {
                a[i][j] += xa[i] * xa[j];
            }
        }
    }
    for (i, r) in a.iter_mut().enumerate().take(p) {
        r[i] += l2;
    }
    let mut w = solve(a, b)
        .ok_or_else(|| DbError::Training("features are collinear; try l2 > 0".into()))?;
    let intercept = w.pop().unwrap_or(0.0);
    Ok(LinearModel { weights: w, intercept })
}

/// Gaussian elimination with partial pivoting; `None` when (numerically) singular.
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    let scale = (0..n).map(|i| a[i][i].abs()).fold(0.0, f64::max);
    let tol = 1e-10 * scale;
    if !(scale > 0.0) {
        return None;
    }
    for c in 0..n {
        let piv = (c..n).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if !(a[piv][c].abs() > tol) {
            return None;
        }
        a.swap(c, piv);
        b.swap(c, piv);
        for r in c + 1..n {
            let f = a[r][c] / a[c][c];
            for k in c..n {
                a[r][k] -= f * a[c][k];
            }
            b[r] -= f * b[c];
        }
    }
    let mut w = vec![0.0; n];
    for i in (0..n).rev() {
        let s: f64 = (i + 1..n).map(|k| a[i][k] * w[k]).sum();
        w[i] = (b[i] - s) / a[i][i];
    }
    Some(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> (Vec<Vec<f64>>, Vec<f64>) {
        let x: Vec<Vec<f64>> = (0..50).map(|i| vec![(i % 7) as f64, (i % 5) as f64]).collect();
        let y = x.iter().map(|r| 3.0 * r[0] - 2.0 * r[1] + 5.0).collect();
        (x, y)
    }

    #[test]
    fn recovers_coefficients() {
        let (x, y) = data();
        let m = fit(&x, &y, 0.0).unwrap();
        assert!((m.weights[0] - 3.0).abs() < 1e-6);
        assert!((m.weights[1] + 2.0).abs() < 1e-6);
        assert!((m.intercept - 5.0).abs() < 1e-6);
    }

    #[test]
    fn collinear_errors_and_l2_fixes_it() {
        let x: Vec<Vec<f64>> = (0..20).map(|i| vec![i as f64, 2.0 * i as f64]).collect();
        let y: Vec<f64> = (0..20).map(|i| i as f64 + 1.0).collect();
        assert!(matches!(fit(&x, &y, 0.0), Err(DbError::Training(m)) if m.contains("collinear")));
        assert!(fit(&x, &y, 0.1).is_ok());
    }
}
