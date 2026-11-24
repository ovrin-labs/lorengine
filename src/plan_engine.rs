//! Read-only census and measured, bounded build planning.
use super::*;
impl Engine {
    pub fn census(&self) -> Result<crate::policy_v2::PolicyCensus> {
        indexer::configured_census(&self.project_root, &self.config)
    }
    pub(super) fn measured_plan(&self, scopes: &[PathBuf], operation: &str) -> Result<WorkPlan> {
        let mut plan = indexer::plan(
            &self.project_root,
            &self.config,
            scopes,
            operation,
            self.store.active_generation_id()?,
        )?;
        if plan.blocked {
            return Ok(plan);
        }
        let census = indexer::census(&self.project_root, &self.config, scopes)?;
        let count = census.by_action.get("embed").map_or(0, |n| n.chunks);
        let sample = indexer::sample(&self.project_root, &self.config, scopes, 200)?;
        let rate = embedder::measure_rate(self.embedder.as_ref(), &sample)?;
        plan.apply_embedding_estimate(count, rate.sample_size as u64, rate.chunks_per_second);
        Ok(plan)
    }
}
