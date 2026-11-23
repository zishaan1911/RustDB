use crate::error::{DbError, DbResult};
use crate::executor::value::Value;
use crate::ml::model::Model;

/// Numeric/boolean values as f64; `None` if any value is NULL.
pub fn to_features(values: &[Value]) -> DbResult<Option<Vec<f64>>> {
    let mut out = Vec::with_capacity(values.len());
    let mut has_null = false;
    for v in values {
        match v {
            Value::Int(i) => out.push(*i as f64),
            Value::Float(f) => out.push(*f),
            Value::Bool(b) => out.push(f64::from(u8::from(*b))),
            Value::Null => has_null = true,
            Value::Text(_) => {
                return Err(DbError::TypeMismatch("PREDICT/TRAIN features must be numeric or boolean".into()))
            }
        }
    }
    Ok(if has_null { None } else { Some(out) })
}

pub fn predict(model: &Model, x: &[Value]) -> DbResult<Value> {
    if x.len() != model.n_features() {
        return Err(DbError::TypeMismatch(format!(
            "model expects {} features, got {}",
            model.n_features(),
            x.len()
        )));
    }
    let Some(f) = to_features(x)? else {
        return Ok(Value::Null);
    };
    Ok(match model {
        Model::Linear(m) => Value::Float(m.predict(&f)),
        Model::Logistic(m) => Value::Float(m.predict(&f)),
        Model::KMeans(m) => Value::Int(m.predict(&f) as i64),
        Model::Tree(m) => Value::Float(m.predict(&f)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml::algorithms::decision_tree::{Node, TreeModel};
    use crate::ml::algorithms::kmeans::KMeansModel;
    use crate::ml::algorithms::linear_regression::LinearModel;

    fn linear() -> Model {
        Model::Linear(LinearModel { weights: vec![2.0, 1.0], intercept: 1.0 })
    }

    #[test]
    fn linear_accepts_int_float_and_bool() {
        let got = predict(&linear(), &[Value::Int(3), Value::Bool(true)]).unwrap();
        assert_eq!(got, Value::Float(8.0));
        assert_eq!(predict(&linear(), &[Value::Float(0.5), Value::Int(0)]).unwrap(), Value::Float(2.0));
    }

    #[test]
    fn wrong_arity_errors() {
        assert_eq!(
            predict(&linear(), &[Value::Int(1)]),
            Err(DbError::TypeMismatch("model expects 2 features, got 1".into()))
        );
    }

    #[test]
    fn null_feature_gives_null_and_text_errors() {
        assert_eq!(predict(&linear(), &[Value::Null, Value::Int(1)]).unwrap(), Value::Null);
        assert!(matches!(
            predict(&linear(), &[Value::Text("a".into()), Value::Int(1)]),
            Err(DbError::TypeMismatch(_))
        ));
    }

    #[test]
    fn kmeans_returns_int_and_tree_float() {
        let k = Model::KMeans(KMeansModel { centroids: vec![vec![0.0], vec![10.0]] });
        assert_eq!(predict(&k, &[Value::Int(9)]).unwrap(), Value::Int(1));
        let leaf = Node { feature: 0, threshold: 0.0, left: 0, right: 0, value: 4.0 };
        let t = Model::Tree(TreeModel { n_features: 1, nodes: vec![leaf] });
        assert_eq!(predict(&t, &[Value::Int(1)]).unwrap(), Value::Float(4.0));
    }
}
