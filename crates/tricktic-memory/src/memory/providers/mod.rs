//! EX-CORE-24..27 own provider leaves and this registration function.
//! No model assignment, cloud default or fallback is enabled here.
use crate::memory::ports::Model;
use std::{collections::BTreeMap, sync::Arc};
pub mod catalog;
pub mod credentials;
pub mod embeddings;
pub mod generation;
pub mod managed;
pub mod registry;
pub mod rerank;
pub type Registry = BTreeMap<String, Arc<dyn Model>>;
pub fn registry() -> Registry {
    BTreeMap::new()
}

pub mod jev;
