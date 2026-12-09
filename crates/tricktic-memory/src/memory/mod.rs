//! Explicit authority selection. The bridge never falls back to the owned store.
pub mod approvals;
mod errors;

pub mod candidates;
pub mod capture;
pub mod clients;
pub mod documents;
pub mod domain;
pub mod evidence;
pub mod feedback;
pub mod graph;
pub mod health;
pub mod insight;
pub mod jobs;
pub mod local_sync;
pub mod mcp;
pub mod operational;
pub mod ports;
pub mod preparation_profile;
pub mod providers;
pub mod quality;
pub mod recovery;
pub mod reference;
mod repository_catalog;
pub mod retrieval;
pub mod runtime_authority;
pub mod safety;
pub mod store;
pub mod virtual_files;

pub mod context;
pub mod control_plane;
pub mod proactive;
pub mod service;
