//! Lorengine's local retrieval kernel.
//!
//! The crate deliberately separates policy, indexing, storage, retrieval, and
//! transport. Files remain authoritative; the index is disposable and
//! reconstructible.

pub mod chunking;
pub mod client;
pub mod config;
pub mod context;
pub mod corpus;
pub mod daemon;
pub mod decide;
pub mod embedder;
pub mod engine;
pub mod error;
pub mod fusion;
pub mod indexer;
pub mod light_store;
pub mod planes;
pub mod planner;
pub mod protocol;
pub mod query_stores;
pub mod reranker;
pub mod service_state;
pub mod store;
pub mod transport;
pub mod types;

pub use error::{Error, Result};

pub mod source_readers;

pub mod instant_hooks;
pub mod policy_v2;
pub mod subject;

mod prepared_query;
