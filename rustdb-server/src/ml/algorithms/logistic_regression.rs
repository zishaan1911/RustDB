use serde::{Deserialize, Serialize};

/// Weights apply to features standardised with `means` / `stds`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogisticModel {
    pub weights: Vec<f64>,
    pub intercept: f64,
    pub means: Vec<f64>,
    pub stds: Vec<f64>,
}

impl LogisticModel {
    /// Probability of class 1.
    pub fn predict(&self, x: &[f64]) -> f64 {
        let t = self.intercept
            + (0..self.weights.len())
                .map(|j| self.weights[j] * (x[j] - self.means[j]) / self.stds[j])
                .sum::<f64>();
        1.0 / (1.0 + (-t).exp())
    }
}

/// Full-batch gradient descent on the log loss. `y` must already be validated as 0/1.
pub fn fit(x: &[Vec<f64>], y: &[f64], learning_rate: f64, epochs: usize, l2: f64) -> LogisticModel {
    let n = x.len() as f64;
    let p = x[0].len();
    let means: Vec<f64> = (0..p).map(|j| x.iter().map(|r| r[j]).sum::<f64>() / n).collect();
    let stds: Vec<f64> = (0..p)
        .map(|j| {
            let s = (x.iter().map(|r| (r[j] - means[j]).powi(2)).sum::<f64>() / n).sqrt();
            // A constant column would divide by zero; it carries no signal anyway.
            if s < 1e-12 { 1.0 } else { s }
        })
        .collect();
    let z: Vec<Vec<f64>> =
        x.iter().map(|r| (0..p).map(|j| (r[j] - means[j]) / stds[j]).collect()).collect();

    let mut w = vec![0.0; p];
    let mut b = 0.0;
    for _ in 0..epochs {
        let mut gw = vec![0.0; p];
        let mut gb = 0.0;
        for (r, t) in z.iter().zip(y) {
            let s = b + r.iter().zip(&w).map(|(v, c)| v * c).sum::<f64>();
            let err = 1.0 / (1.0 + (-s).exp()) - t;
            gb += err;
            for j in 0..p {
                gw[j] += err * r[j];
            }
        }
        b -= learning_rate * gb / n;
        for j in 0..p {
            w[j] -= learning_rate * (gw[j] / n + l2 * w[j]);
        }
    }
    LogisticModel { weights: w, intercept: b, means, stds }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_a_threshold() {
        let x: Vec<Vec<f64>> = (0..40).map(|i| vec![i as f64]).collect();
        let y: Vec<f64> = (0..40).map(|i| if i >= 20 { 1.0 } else { 0.0 }).collect();
        let m = fit(&x, &y, 0.1, 500, 0.0);
        let hits = x.iter().zip(&y).filter(|(r, t)| (m.predict(r) >= 0.5) == (**t == 1.0)).count();
        assert!(hits as f64 / 40.0 >= 0.95);
    }
}
