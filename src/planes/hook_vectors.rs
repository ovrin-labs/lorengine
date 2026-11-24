//! Checkpoint-prepared, bounded dense retrieval; no full vector scan.
use crate::{light_store::LightStore, types::PlaneHit, Result};
use std::{path::Path, time::Instant};
pub fn search(
    path: &Path,
    prompt: &str,
    deadline: Instant,
    generation: &str,
) -> Result<Vec<PlaneHit>> {
    LightStore::open_read_only(path, deadline)?.dense_query(prompt, deadline, generation)
}

pub fn search_for(
    path: &Path,
    prompt: &str,
    deadline: Instant,
    generation: &str,
    identity: crate::source_readers::CallerIdentity,
) -> Result<Vec<PlaneHit>> {
    LightStore::open_read_only(path, deadline)?
        .for_caller(identity)
        .dense_query(prompt, deadline, generation)
}
