use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KMeansModel {
    pub centroids: Vec<Vec<f64>>,
}

impl KMeansModel {
    /// Index of the nearest centroid.
    pub fn predict(&self, x: &[f64]) -> usize {
        nearest(&self.centroids, x).0
    }

    /// Sum of squared distances from each row to its nearest centroid.
    pub fn inertia(&self, x: &[Vec<f64>]) -> f64 {
        x.iter().map(|r| nearest(&self.centroids, r).1).sum()
    }
}

fn dist2(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(p, q)| (p - q).powi(2)).sum()
}

fn nearest(centroids: &[Vec<f64>], x: &[f64]) -> (usize, f64) {
    let mut best = (0, f64::INFINITY);
    for (i, c) in centroids.iter().enumerate() {
        let d = dist2(c, x);
        if d < best.1 {
            best = (i, d);
        }
    }
    best
}

/// Small deterministic xorshift64 so a given seed always yields the same clustering.
struct Rng(u64);

impl Rng {
    fn new(seed: i64) -> Rng {
        let s = (seed as u64) ^ 0x9E37_79B9_7F4A_7C15;
        Rng(if s == 0 { 0x9E37_79B9_7F4A_7C15 } else { s })
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// k-means++ initialisation followed by Lloyd iterations. Requires `1 <= k <= x.len()`.
pub fn fit(x: &[Vec<f64>], k: usize, max_iter: usize, seed: i64) -> KMeansModel {
    let mut rng = Rng::new(seed);
    let mut centroids = vec![x[(rng.next_u64() % x.len() as u64) as usize].clone()];
    while centroids.len() < k {
        let d: Vec<f64> = x.iter().map(|r| nearest(&centroids, r).1).collect();
        let total: f64 = d.iter().sum();
        let pick = if total > 0.0 {
            let target = rng.next_f64() * total;
            let mut acc = 0.0;
            // Fall back to the last row if rounding leaves `target` just above the running sum.
            d.iter()
                .position(|v| {
                    acc += v;
                    acc > target
                })
                .unwrap_or(x.len() - 1)
        } else {
            (rng.next_u64() % x.len() as u64) as usize
        };
        centroids.push(x[pick].clone());
    }

    let p = x[0].len();
    let mut assign = vec![usize::MAX; x.len()];
    for _ in 0..max_iter {
        let mut changed = false;
        for (a, r) in assign.iter_mut().zip(x) {
            let c = nearest(&centroids, r).0;
            changed |= *a != c;
            *a = c;
        }
        if !changed {
            break;
        }
        let mut sums = vec![vec![0.0; p]; k];
        let mut counts = vec![0usize; k];
        for (a, r) in assign.iter().zip(x) {
            counts[*a] += 1;
            for j in 0..p {
                sums[*a][j] += r[j];
            }
        }
        for c in 0..k {
            // An empty cluster keeps its old centroid.
            if counts[c] > 0 {
                centroids[c] = sums[c].iter().map(|s| s / counts[c] as f64).collect();
            }
        }
    }
    KMeansModel { centroids }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blobs() -> Vec<Vec<f64>> {
        let mut x = Vec::new();
        for i in 0..10 {
            let d = i as f64 * 0.1;
            x.push(vec![d, d]);
            x.push(vec![10.0 + d, 10.0 - d]);
        }
        x
    }

    #[test]
    fn finds_two_clusters_deterministically() {
        let x = blobs();
        let m = fit(&x, 2, 100, 42);
        assert_ne!(m.predict(&[0.0, 0.0]), m.predict(&[10.0, 10.0]));
        assert!(m.inertia(&x) < 20.0);
        assert_eq!(m, fit(&x, 2, 100, 42));
    }
}
