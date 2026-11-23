use serde::{Deserialize, Serialize};

/// Flat node list; the root is index 0. A node is a leaf when `left == 0` (no child is the root).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub feature: usize,
    pub threshold: f64,
    pub left: usize,
    pub right: usize,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeModel {
    pub n_features: usize,
    pub nodes: Vec<Node>,
}

impl TreeModel {
    pub fn predict(&self, x: &[f64]) -> f64 {
        let mut i = 0;
        while self.nodes[i].left != 0 {
            let n = &self.nodes[i];
            i = if x[n.feature] <= n.threshold { n.left } else { n.right };
        }
        self.nodes[i].value
    }
}

/// Regression tree: splits maximise variance reduction, thresholds sit at midpoints between
/// sorted distinct values, leaves predict the mean.
pub fn fit(x: &[Vec<f64>], y: &[f64], max_depth: usize, min_samples_split: usize) -> TreeModel {
    let mut tree = TreeModel { n_features: x[0].len(), nodes: Vec::new() };
    build(&mut tree.nodes, x, y, (0..x.len()).collect(), 0, max_depth, min_samples_split);
    tree
}

fn build(
    nodes: &mut Vec<Node>,
    x: &[Vec<f64>],
    y: &[f64],
    idx: Vec<usize>,
    depth: usize,
    max_depth: usize,
    min_split: usize,
) -> usize {
    let at = nodes.len();
    let n = idx.len() as f64;
    let total: f64 = idx.iter().map(|&i| y[i]).sum();
    nodes.push(Node { feature: 0, threshold: 0.0, left: 0, right: 0, value: total / n });
    if depth >= max_depth || idx.len() < min_split {
        return at;
    }

    // Maximising sum_l^2/n_l + sum_r^2/n_r is the same as minimising the children's SSE.
    let baseline = total * total / n;
    let mut best: Option<(f64, usize, f64)> = None;
    for f in 0..x[0].len() {
        let mut order = idx.clone();
        order.sort_by(|&a, &b| x[a][f].total_cmp(&x[b][f]));
        let mut left_sum = 0.0;
        for k in 0..order.len() - 1 {
            left_sum += y[order[k]];
            let (lo, hi) = (x[order[k]][f], x[order[k + 1]][f]);
            if lo == hi {
                continue;
            }
            let (nl, nr) = ((k + 1) as f64, n - (k + 1) as f64);
            let right_sum = total - left_sum;
            let score = left_sum * left_sum / nl + right_sum * right_sum / nr;
            if score - baseline > 1e-12 && best.map_or(true, |b| score > b.0) {
                let mid = (lo + hi) / 2.0;
                // Adjacent floats can round the midpoint up to `hi`, which would misroute it.
                best = Some((score, f, if mid >= hi { lo } else { mid }));
            }
        }
    }
    let Some((_, feature, threshold)) = best else {
        return at;
    };

    let (l, r): (Vec<usize>, Vec<usize>) = idx.into_iter().partition(|&i| x[i][feature] <= threshold);
    let left = build(nodes, x, y, l, depth + 1, max_depth, min_split);
    let right = build(nodes, x, y, r, depth + 1, max_depth, min_split);
    let node = &mut nodes[at];
    node.feature = feature;
    node.threshold = threshold;
    node.left = left;
    node.right = right;
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step() -> (Vec<Vec<f64>>, Vec<f64>) {
        let x: Vec<Vec<f64>> = (0..10).map(|i| vec![i as f64]).collect();
        let y = (0..10).map(|i| if i < 5 { 1.0 } else { 9.0 }).collect();
        (x, y)
    }

    fn depth(t: &TreeModel, i: usize) -> usize {
        if t.nodes[i].left == 0 {
            0
        } else {
            1 + depth(t, t.nodes[i].left).max(depth(t, t.nodes[i].right))
        }
    }

    #[test]
    fn fits_step_function_at_depth_one() {
        let (x, y) = step();
        let t = fit(&x, &y, 1, 2);
        assert_eq!(t.nodes.len(), 3);
        assert_eq!(t.nodes[0].threshold, 4.5);
        assert_eq!(t.predict(&[2.0]), 1.0);
        assert_eq!(t.predict(&[7.0]), 9.0);
    }

    #[test]
    fn respects_max_depth() {
        let x: Vec<Vec<f64>> = (0..32).map(|i| vec![i as f64]).collect();
        let y: Vec<f64> = (0..32).map(|i| (i * i) as f64).collect();
        assert_eq!(depth(&fit(&x, &y, 2, 2), 0), 2);
        assert_eq!(fit(&x, &y, 0, 2).nodes.len(), 1);
    }
}
