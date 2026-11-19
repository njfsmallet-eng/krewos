//! Optional dream-claim failure injection for integration tests (`test-seams` feature).

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::StoreError;
use crate::ids::AgentId;

#[derive(Default)]
pub(crate) struct DreamClaimTestSeam {
    fail_agents: Mutex<HashSet<String>>,
    fail_attempts: AtomicUsize,
}

impl DreamClaimTestSeam {
    pub fn set_always_fail(&self, agent_id: &str) {
        self.fail_agents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(agent_id.to_string());
    }

    pub fn attempt_count(&self) -> usize {
        self.fail_attempts.load(Ordering::SeqCst)
    }

    pub fn claim_dream_job_check(&self, agent: &AgentId) -> Result<(), StoreError> {
        if !self
            .fail_agents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(agent.as_str())
        {
            return Ok(());
        }
        self.fail_attempts.fetch_add(1, Ordering::SeqCst);
        Err(StoreError::Internal {
            detail: "test seam: dream claim forced to fail".into(),
        })
    }
}
