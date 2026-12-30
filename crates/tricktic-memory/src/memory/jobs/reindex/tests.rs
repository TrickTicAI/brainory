//! Isolated reindex lifecycle qualification.
use super::*;
use crate::memory::{
    jobs::Worker,
    providers::{credentials::Custody, registry::adapters},
};
use memory_protocol::memory::{ActorKind, Dispatch, DispatchReply, Mode, ADAPTER_VERSION};
use std::sync::atomic::{AtomicUsize, Ordering};
mod account;
mod continuous;
mod fences;
mod fixture;
mod idle_recheck;
mod lifecycle;
mod query;
mod query_sharing;
mod reliability;
mod transport;
use fixture::Fixture;
fn id(value: &Value) -> Uuid {
    value["id"].as_str().unwrap().parse().unwrap()
}
fn confirm(preview: &Value) -> Value {
    json!({"preview_id":preview["id"],"preview_revision":preview["revision"],"digest":preview["digest"]})
}
