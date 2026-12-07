//! GPU/VRAM slot scheduler (PSD §3.2, M1-07): admission control for local
//! inference. One semaphore per `(provider_id, model_id)` bounds how many
//! turns may hit the same model at once (`max_concurrent_turns`) — a
//! single-GPU box thrashes VRAM when two agents swap models mid-run, so
//! admission also carries loaded-model affinity: among candidate models,
//! already-loaded ones are admitted first (`acquire_among`), and a caller
//! that must block, blocks on the highest-priority candidate instead of
//! pulling a second model onto the GPU.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, TryAcquireError};

/// Scheduler configuration.
#[derive(Debug, Clone)]
pub struct SlotSchedulerConfig {
    /// Turns allowed concurrently against ONE `(provider_id, model_id)`.
    pub max_concurrent_turns: usize,
}

impl Default for SlotSchedulerConfig {
    fn default() -> Self {
        // Local LLM servers (LM Studio/Ollama default) serve one turn at a
        // time without queuing themselves; queue in the supervisor instead.
        Self {
            max_concurrent_turns: 1,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SlotError {
    #[error("max_concurrent_turns must be >= 1, got {0}")]
    InvalidLimit(usize),
}

type SlotMap = BTreeMap<(String, String), Arc<Semaphore>>;

/// Admission scheduler. Clone-friendly via `Arc` at the call site.
#[derive(Debug)]
pub struct SlotScheduler {
    config: SlotSchedulerConfig,
    slots: Mutex<SlotMap>,
}

/// One admitted turn. Drop releases the slot (RAII — no explicit return).
#[derive(Debug)]
pub struct SlotPermit {
    _permit: OwnedSemaphorePermit,
    provider: String,
    model: String,
}

impl SlotPermit {
    /// The slot this permit holds (exposed for telemetry/logging).
    #[must_use]
    pub fn slot(&self) -> (&str, &str) {
        (&self.provider, &self.model)
    }
}

/// A candidate model for admission (from the discovery engine's output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCandidate {
    pub provider: String,
    pub model_id: String,
}

impl SlotScheduler {
    /// # Errors
    /// Fails when the configured limit is zero.
    pub fn new(config: SlotSchedulerConfig) -> Result<Self, SlotError> {
        if config.max_concurrent_turns == 0 {
            return Err(SlotError::InvalidLimit(config.max_concurrent_turns));
        }
        Ok(Self {
            config,
            slots: Mutex::new(BTreeMap::new()),
        })
    }

    /// Scheduler with the default configuration (limit 1 per slot).
    ///
    /// # Errors
    /// Never in practice; the default limit is always valid.
    pub fn default_config() -> Result<Self, SlotError> {
        Self::new(SlotSchedulerConfig::default())
    }

    fn slot_key(provider: &str, model: &str) -> (String, String) {
        (provider.to_string(), model.to_string())
    }

    async fn semaphore_for(&self, provider: &str, model: &str) -> Arc<Semaphore> {
        let key = Self::slot_key(provider, model);
        let mut slots = self.slots.lock().await;
        slots
            .entry(key)
            .or_insert_with(|| Arc::new(Semaphore::new(self.config.max_concurrent_turns)))
            .clone()
    }

    /// Admit one turn for `(provider, model)`, waiting while the model's
    /// slot is saturated.
    pub async fn acquire(&self, provider: &str, model: &str) -> SlotPermit {
        let semaphore = self.semaphore_for(provider, model).await;
        // A semaphore created here is never closed, so acquire cannot fail.
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("slot semaphore is never closed");
        SlotPermit {
            _permit: permit,
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    /// Admit without waiting: `None` when the slot is currently saturated.
    pub async fn try_acquire(&self, provider: &str, model: &str) -> Option<SlotPermit> {
        let semaphore = self.semaphore_for(provider, model).await;
        match semaphore.clone().try_acquire_owned() {
            Ok(permit) => Some(SlotPermit {
                _permit: permit,
                provider: provider.to_string(),
                model: model.to_string(),
            }),
            Err(TryAcquireError::NoPermits) => None,
            Err(TryAcquireError::Closed) => unreachable!("slot semaphore is never closed"),
        }
    }

    /// Loaded-first admission order (stable): candidates whose model is in
    /// `loaded_ids` come before the rest, preserving caller order inside
    /// each group. Loaded-model affinity: serving an in-memory model never
    /// evicts it for an unloaded one.
    #[must_use]
    pub fn loaded_first_order(
        &self,
        candidates: &[ModelCandidate],
        loaded_ids: &HashSet<String>,
    ) -> Vec<ModelCandidate> {
        let (loaded, unloaded): (Vec<_>, Vec<_>) = candidates
            .iter()
            .cloned()
            .partition(|c| loaded_ids.contains(&c.model_id));
        loaded.into_iter().chain(unloaded).collect()
    }

    /// Admit a turn for the best candidate: try each candidate in
    /// loaded-first order without waiting; the first one with a free slot
    /// wins. When every slot is saturated, block on the FIRST candidate
    /// (the loaded one, when any is loaded) rather than admitting a
    /// second model onto the GPU.
    pub async fn acquire_among(
        &self,
        candidates: &[ModelCandidate],
        loaded_ids: &HashSet<String>,
    ) -> SlotPermit {
        let order = self.loaded_first_order(candidates, loaded_ids);
        let first = order
            .first()
            .cloned()
            .expect("acquire_among requires at least one candidate");
        for candidate in &order {
            if let Some(permit) = self
                .try_acquire(&candidate.provider, &candidate.model_id)
                .await
            {
                return permit;
            }
        }
        self.acquire(&first.provider, &first.model_id).await
    }

    /// Non-blocking admission in loaded-first order: the FIRST slot
    /// with a free permit wins; if every candidate is saturated the
    /// caller is told to defer (None) instead of queueing a request
    /// thread. This is what a supervisor tick uses to admit the wave
    /// plan's agents without ever blocking the control plane.
    pub async fn try_acquire_among(
        &self,
        candidates: &[ModelCandidate],
        loaded_ids: &HashSet<String>,
    ) -> Option<SlotPermit> {
        let order = self.loaded_first_order(candidates, loaded_ids);
        for candidate in &order {
            if let Some(permit) = self
                .try_acquire(&candidate.provider, &candidate.model_id)
                .await
            {
                return Some(permit);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn candidate(provider: &str, model: &str) -> ModelCandidate {
        ModelCandidate {
            provider: provider.to_string(),
            model_id: model.to_string(),
        }
    }

    #[tokio::test]
    async fn same_slot_never_exceeds_max_concurrent_turns() {
        let scheduler = SlotScheduler::new(SlotSchedulerConfig {
            max_concurrent_turns: 2,
        })
        .expect("valid limit");
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let scheduler = Arc::new(scheduler);
        let mut handles = Vec::new();
        for _ in 0..10 {
            let scheduler = Arc::clone(&scheduler);
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            handles.push(tokio::spawn(async move {
                let permit = scheduler.acquire("ollama", "deepseek-r1:latest").await;
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                live.fetch_sub(1, Ordering::SeqCst);
                drop(permit);
            }));
        }
        for handle in handles {
            handle.await.expect("task");
        }
        assert_eq!(peak.load(Ordering::SeqCst), 2, "exactly the limit may run");
    }

    #[tokio::test]
    async fn different_provider_or_model_slots_are_independent() {
        let scheduler = SlotScheduler::default_config().expect("valid limit");
        let a = scheduler.acquire("ollama", "a").await;
        let b = scheduler.acquire("ollama", "b").await;
        let c = scheduler.acquire("lm_studio", "a").await;
        assert_eq!(a.slot(), ("ollama", "a"));
        assert_eq!(b.slot(), ("ollama", "b"));
        assert_eq!(c.slot(), ("lm_studio", "a"));
    }

    #[tokio::test]
    async fn drop_releases_the_slot_and_try_acquire_reflects_it() {
        let scheduler = SlotScheduler::default_config().expect("valid limit");
        let permit = scheduler.try_acquire("vllm", "m1").await.expect("free");
        assert!(
            scheduler.try_acquire("vllm", "m1").await.is_none(),
            "saturated at limit 1"
        );
        drop(permit);
        assert!(
            scheduler.try_acquire("vllm", "m1").await.is_some(),
            "dropping the permit releases the slot"
        );
    }

    #[tokio::test]
    async fn try_acquire_among_never_blocks_and_holds_loaded_first() {
        use std::time::Duration;
        let s = SlotScheduler::new(SlotSchedulerConfig {
            max_concurrent_turns: 1,
        })
        .expect("scheduler");
        let hot = candidate("lm_studio", "qwen3-8b");
        let cold = candidate("lm_studio", "qwen3-32b");
        let loaded: HashSet<String> = ["lm_studio:qwen3-8b".to_string()].into_iter().collect();

        // First admission wins immediately.
        let p1 = s
            .try_acquire_among(&[hot.clone(), cold.clone()], &loaded)
            .await
            .expect("admitted");
        assert_eq!(p1.slot(), ("lm_studio", "qwen3-8b"), "loaded-first order");

        // The held slot's key saturated -> None, NOT a blocking wait.
        // (Saturation is per (provider, model) key — 'cold' would have
        // its own free permit, so defer is asserted on 'hot' alone.)
        let none = tokio::time::timeout(
            Duration::from_millis(150),
            s.try_acquire_among(std::slice::from_ref(&hot), &loaded),
        )
        .await
        .expect("returned without blocking");
        assert!(none.is_none(), "saturated slots defer, never block");

        // RAII release -> next try admits again.
        drop(p1);
        let p2 = s
            .try_acquire_among(&[hot.clone(), cold.clone()], &loaded)
            .await
            .expect("readmitted");
        assert_eq!(p2.slot(), ("lm_studio", "qwen3-8b"));
        drop(p2);
        drop(cold);
    }

    #[test]
    fn loaded_first_order_is_stable_and_partitions() {
        let scheduler = SlotScheduler::default_config().expect("valid limit");
        let candidates = vec![
            candidate("ollama", "cold-1"),
            candidate("ollama", "hot-1"),
            candidate("ollama", "cold-2"),
            candidate("ollama", "hot-2"),
        ];
        let loaded: HashSet<String> = ["hot-2".to_string(), "hot-1".to_string()].into();
        let order = scheduler.loaded_first_order(&candidates, &loaded);
        assert_eq!(
            order
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            ["hot-1", "hot-2", "cold-1", "cold-2"],
            "loaded models first, caller order stable inside each group"
        );
    }

    #[tokio::test]
    async fn acquire_among_prefers_loaded_then_falls_back_then_blocks_on_first() {
        let scheduler = SlotScheduler::default_config().expect("valid limit");
        let hot = candidate("ollama", "hot");
        let cold = candidate("ollama", "cold");
        let loaded: HashSet<String> = ["hot".to_string()].into();

        // Loaded candidate with a free slot wins.
        let permit = scheduler
            .acquire_among(&[cold.clone(), hot.clone()], &loaded)
            .await;
        assert_eq!(permit.slot(), ("ollama", "hot"));

        // Loaded slot saturated → the free unloaded candidate is admitted
        // (better than idling)...
        let permit = scheduler
            .acquire_among(&[cold.clone(), hot.clone()], &loaded)
            .await;
        assert_eq!(permit.slot(), ("ollama", "cold"));

        // ...but when EVERY candidate's slot is saturated (both permits
        // above are still held), admission blocks on the loaded
        // (first-priority) candidate instead of loading a second model.
        // Proven by timeout, not by hanging the test.
        let wait = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            scheduler.acquire_among(&[cold, hot], &loaded),
        )
        .await;
        assert!(wait.is_err(), "must block, not steal a second VRAM slot");
    }

    #[test]
    fn zero_limit_is_rejected() {
        assert!(matches!(
            SlotScheduler::new(SlotSchedulerConfig {
                max_concurrent_turns: 0
            }),
            Err(SlotError::InvalidLimit(0))
        ));
    }
}
