use crate::error::{DbError, DbResult};
use crate::ml::model::Model;

pub fn encode(model: &Model) -> DbResult<String> {
    serde_json::to_string(model).map_err(|e| DbError::Internal(format!("cannot encode model: {e}")))
}

/// Rejects malformed text and trees whose indices could loop or index out of bounds.
pub fn decode(text: &str) -> DbResult<Model> {
    let bad = |e: String| DbError::Storage(format!("corrupt model: {e}"));
    let model: Model = serde_json::from_str(text).map_err(|e| bad(e.to_string()))?;
    if let Model::Tree(t) = &model {
        let n = t.nodes.len();
        // Children must come after their parent, which guarantees prediction terminates.
        let ok = n > 0
            && t.nodes.iter().enumerate().all(|(i, nd)| {
                nd.left == 0 || (nd.left > i && nd.left < n && nd.right > i && nd.right < n && nd.feature < t.n_features)
            });
        if !ok {
            return Err(bad("invalid tree".into()));
        }
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml::algorithms::decision_tree::{Node, TreeModel};
    use crate::ml::algorithms::kmeans::KMeansModel;
    use crate::ml::algorithms::linear_regression::LinearModel;
    use crate::ml::algorithms::logistic_regression::LogisticModel;

    #[test]
    fn round_trips_every_kind() {
        let leaf = |v| Node { feature: 0, threshold: 0.0, left: 0, right: 0, value: v };
        let root = Node { feature: 0, threshold: 0.1 + 0.2, left: 1, right: 2, value: 3.0 };
        let models = [
            Model::Linear(LinearModel { weights: vec![1.0 / 3.0, -2.5], intercept: 1e-9 }),
            Model::Logistic(LogisticModel {
                weights: vec![0.7],
                intercept: -0.1,
                means: vec![3.0],
                stds: vec![1.5],
            }),
            Model::KMeans(KMeansModel { centroids: vec![vec![1.0, 2.0], vec![3.0, 4.0]] }),
            Model::Tree(TreeModel { n_features: 1, nodes: vec![root, leaf(1.0), leaf(2.0)] }),
        ];
        for m in models {
            assert_eq!(decode(&encode(&m).unwrap()).unwrap(), m);
        }
    }

    #[test]
    fn bad_text_is_a_storage_error() {
        assert!(matches!(decode("not json"), Err(DbError::Storage(_))));
        let looping = r#"{"Tree":{"n_features":1,"nodes":[{"feature":0,"threshold":0.0,"left":1,"right":0,"value":0.0},{"feature":0,"threshold":0.0,"left":0,"right":0,"value":0.0}]}}"#;
        assert!(matches!(decode(looping), Err(DbError::Storage(_))));
    }
}
