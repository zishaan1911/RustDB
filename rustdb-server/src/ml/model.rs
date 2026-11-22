use serde::{Deserialize, Serialize};

use crate::error::{DbError, DbResult};
use crate::ml::algorithms::decision_tree::TreeModel;
use crate::ml::algorithms::kmeans::KMeansModel;
use crate::ml::algorithms::linear_regression::LinearModel;
use crate::ml::algorithms::logistic_regression::LogisticModel;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Algorithm {
    LinearRegression,
    LogisticRegression,
    KMeans,
    DecisionTree,
}

impl Algorithm {
    /// Case-insensitive; accepts the names returned by `as_str`.
    pub fn parse(s: &str) -> DbResult<Algorithm> {
        match s.to_ascii_lowercase().as_str() {
            "linear_regression" => Ok(Algorithm::LinearRegression),
            "logistic_regression" => Ok(Algorithm::LogisticRegression),
            "kmeans" => Ok(Algorithm::KMeans),
            "decision_tree" => Ok(Algorithm::DecisionTree),
            _ => Err(DbError::Training(format!("unknown algorithm {s}"))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Algorithm::LinearRegression => "linear_regression",
            Algorithm::LogisticRegression => "logistic_regression",
            Algorithm::KMeans => "kmeans",
            Algorithm::DecisionTree => "decision_tree",
        }
    }

    pub fn needs_target(&self) -> bool {
        *self != Algorithm::KMeans
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Model {
    Linear(LinearModel),
    Logistic(LogisticModel),
    KMeans(KMeansModel),
    Tree(TreeModel),
}

impl Model {
    pub fn algorithm(&self) -> Algorithm {
        match self {
            Model::Linear(_) => Algorithm::LinearRegression,
            Model::Logistic(_) => Algorithm::LogisticRegression,
            Model::KMeans(_) => Algorithm::KMeans,
            Model::Tree(_) => Algorithm::DecisionTree,
        }
    }

    pub fn n_features(&self) -> usize {
        match self {
            Model::Linear(m) => m.weights.len(),
            Model::Logistic(m) => m.weights.len(),
            Model::KMeans(m) => m.centroids.first().map_or(0, Vec::len),
            Model::Tree(m) => m.n_features,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trips_and_is_case_insensitive() {
        for a in [
            Algorithm::LinearRegression,
            Algorithm::LogisticRegression,
            Algorithm::KMeans,
            Algorithm::DecisionTree,
        ] {
            assert_eq!(Algorithm::parse(a.as_str()), Ok(a));
        }
        assert_eq!(Algorithm::parse("KMeans"), Ok(Algorithm::KMeans));
        assert!(matches!(Algorithm::parse("svm"), Err(DbError::Training(_))));
    }

    #[test]
    fn only_kmeans_needs_no_target() {
        assert!(!Algorithm::KMeans.needs_target());
        assert!(Algorithm::DecisionTree.needs_target());
    }

    #[test]
    fn model_reports_algorithm_and_features() {
        let m = Model::Linear(LinearModel { weights: vec![1.0, 2.0], intercept: 0.0 });
        assert_eq!(m.algorithm(), Algorithm::LinearRegression);
        assert_eq!(m.n_features(), 2);
    }
}
