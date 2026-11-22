//! In-database machine learning: training, prediction and model (de)serialization.

pub mod algorithms;
pub mod inference;
pub mod metadata;
pub mod model;
pub mod serialization;
pub mod trainer;

pub use metadata::ModelInfo;
pub use model::{Algorithm, Model};
