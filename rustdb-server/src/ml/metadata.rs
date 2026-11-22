use std::collections::BTreeMap;

use serde::Serialize;

/// What `SHOW MODELS` / the models API reports about a trained model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelInfo {
    pub name: String,
    pub algorithm: String,
    pub table: String,
    pub features: Vec<String>,
    pub target: Option<String>,
    pub rows: u64,
    pub metrics: BTreeMap<String, f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_to_json() {
        let info = ModelInfo {
            name: "m".into(),
            algorithm: "kmeans".into(),
            table: "t".into(),
            features: vec!["a".into()],
            target: None,
            rows: 3,
            metrics: BTreeMap::from([("inertia".to_string(), 1.5)]),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"target\":null"));
        assert!(json.contains("\"inertia\":1.5"));
    }
}
