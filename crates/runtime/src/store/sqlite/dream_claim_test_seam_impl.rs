//! `SqliteStore` test-seam API (`test-seams` feature only).

use super::SqliteStore;
use crate::ids::AgentId;
use crate::store::StoreError;

#[cfg(feature = "test-seams")]
impl SqliteStore {
    pub fn test_seam_set_dream_claim_always_fails(&self, agent_id: &str) {
        self.dream_claim_test.set_always_fail(agent_id);
    }

    pub fn test_seam_dream_claim_failure_attempt_count(&self) -> usize {
        self.dream_claim_test.attempt_count()
    }

    pub(crate) fn test_seam_check_dream_claim(&self, agent: &AgentId) -> Result<(), StoreError> {
        self.dream_claim_test.claim_dream_job_check(agent)
    }
}
