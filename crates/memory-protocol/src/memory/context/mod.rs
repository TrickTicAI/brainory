//! Frozen task-context-pack/v1 contract, Metrix 2f02e08c. Inputs never grant access.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
mod input;
mod pack;
pub use input::*;
pub use pack::*;
mod requests;
pub use requests::*;
