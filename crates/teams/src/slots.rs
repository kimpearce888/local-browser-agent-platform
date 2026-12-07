//! Team slot planning — the bridge to the GPU/VRAM Slot Scheduler
//! (PSD §3.2 / M1-07, integrated per M3-06, ADR-039).
//!
//! The pure part: for a validated team, compute per-WAVE slot plans —
//! each wave lists the agents that run concurrently and the exact
//! (provider, model) candidate each will request from
//! `agent_runtime::slot_scheduler::SlotScheduler::acquire_among`. Each
//! agent is bound to a UNIQUE browser slot index (0..n): two agents
//! never share a browser — the isolation the concurrent-4-agent
//! acceptance test (M3-08) relies on.
//!
//! The impure part (real semaphore acquisition with RAII permits)
//! stays in the caller — the API layer holds permits while a wave
//! executes. This module is the plan the caller executes.

use serde::{Deserialize, Serialize};

use crate::spec::{execution_waves, AgentSpec, TeamSpec};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBinding {
    pub agent: String,
    /// Unique per-team browser slot index; agent i owns browser i.
    pub browser_index: usize,
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveSlotPlan {
    pub wave: usize,
    /// Tasks in this wave (run concurrently).
    pub tasks: Vec<String>,
    /// Distinct agents needed this wave, each with its browser binding
    /// and its slot-scheduler candidate.
    pub agents: Vec<AgentBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSlotPlan {
    pub team: String,
    /// Agent → unique browser binding across the whole team.
    pub bindings: Vec<AgentBinding>,
    /// Per-wave execution plans, in order.
    pub waves: Vec<WaveSlotPlan>,
}

/// Build the full plan for a VALIDATED team. Invalid specs return an
/// error (validate() first; this is the API layer's contract).
pub fn plan(team: &TeamSpec) -> Result<TeamSlotPlan, crate::spec::DagError> {
    crate::spec::validate(team)
        .map_err(|errors| crate::spec::DagError::Invalid(errors.join("; ")))?;
    // Deterministic order FIRST, then contiguous indexes: agent at
    // sorted position i owns browser i (unique per team).
    let mut agents: Vec<&AgentSpec> = team.agents.iter().collect();
    agents.sort_by(|a, b| a.name.cmp(&b.name));
    let bindings: Vec<AgentBinding> = agents
        .into_iter()
        .enumerate()
        .map(|(i, a)| AgentBinding {
            agent: a.name.clone(),
            browser_index: i,
            provider: a.provider.clone(),
            model: a.model.clone(),
        })
        .collect();
    let binding_of: std::collections::BTreeMap<&str, AgentBinding> = bindings
        .iter()
        .map(|b| (b.agent.as_str(), b.clone()))
        .collect();

    let mut waves = Vec::new();
    for (w, tasks) in execution_waves(team).into_iter().enumerate() {
        let mut agent_names: Vec<&str> = tasks
            .iter()
            .filter_map(|tid| {
                team.tasks
                    .iter()
                    .find(|t| t.id == *tid)
                    .map(|t| t.agent.as_str())
            })
            .collect();
        agent_names.sort_unstable();
        agent_names.dedup();
        let agents = agent_names
            .into_iter()
            .filter_map(|n| binding_of.get(n).cloned())
            .collect();
        waves.push(WaveSlotPlan {
            wave: w,
            tasks,
            agents,
        });
    }
    Ok(TeamSlotPlan {
        team: team.name.clone(),
        bindings,
        waves,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn four_agent_team() -> TeamSpec {
        serde_json::from_value(json!({
            "name": "quad",
            "agents": [
                {"name": "agent-d", "provider": "lm_studio", "model": "m4"},
                {"name": "agent-b", "provider": "lm_studio", "model": "m2"},
                {"name": "agent-c", "provider": "ollama", "model": "m3"},
                {"name": "agent-a", "provider": "lm_studio", "model": "m1"}
            ],
            "tasks": [
                {"id": "t1", "agent": "agent-a"},
                {"id": "t2", "agent": "agent-b"},
                {"id": "t3", "agent": "agent-c", "depends_on": ["t1"]},
                {"id": "t4", "agent": "agent-d", "depends_on": ["t2"]},
                {"id": "t5", "agent": "agent-a", "depends_on": ["t3", "t4"]}
            ],
        }))
        .expect("team")
    }

    #[test]
    fn bindings_are_unique_and_sorted_and_waves_carry_concurrent_agents() {
        let t = four_agent_team();
        let p = plan(&t).expect("plan");
        // Unique, deterministic (sorted by name), contiguous indexes.
        let names: Vec<&str> = p.bindings.iter().map(|b| b.agent.as_str()).collect();
        assert_eq!(names, vec!["agent-a", "agent-b", "agent-c", "agent-d"]);
        assert_eq!(
            p.bindings
                .iter()
                .map(|b| b.browser_index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "browser slot indexes are unique per team"
        );

        // Wave 0: t1 (a) + t2 (b) concurrently — two agents, two slots.
        let w0 = &p.waves[0];
        assert_eq!(w0.wave, 0);
        assert_eq!(w0.tasks, vec!["t1", "t2"]);
        assert_eq!(
            w0.agents
                .iter()
                .map(|a| a.agent.as_str())
                .collect::<Vec<_>>(),
            vec!["agent-a", "agent-b"]
        );
        // Wave 1: t3 (c) + t4 (d).
        let w1 = &p.waves[1];
        assert_eq!(w1.tasks, vec!["t3", "t4"]);
        assert_eq!(
            w1.agents
                .iter()
                .map(|a| a.agent.as_str())
                .collect::<Vec<_>>(),
            vec!["agent-c", "agent-d"]
        );
        // Wave 2: t5 (a) — the same agent keeps ITS SAME binding.
        let w2 = &p.waves[2];
        assert_eq!(w2.tasks, vec!["t5"]);
        assert_eq!(w2.agents[0].browser_index, p.bindings[0].browser_index);
    }

    /// M3-08 ACCEPTANCE GATE (PSD §3.6): CONCURRENT isolation for a
    /// four-agent team — the property the split-sandbox design rests
    /// on. Wave-0's two agents (distinct (provider, model) keys) admit
    /// CONCURRENTLY under a shared scheduler whose per-key budget is
    /// 1; two agents on the SAME key can never both hold a permit
    /// (one defers); and the four browser bindings stay unique, each
    /// agent keeping ITS binding across waves. Real scheduler, real
    /// permits, real RAII drops — not a mock.
    #[tokio::test]
    async fn four_agent_concurrent_isolation() {
        let team = four_agent_team();
        let p = plan(&team).expect("plan");

        // ---- binding isolation (static, whole team) ----
        assert_eq!(p.bindings.len(), 4, "one binding per agent");
        let mut idxs: Vec<usize> = p.bindings.iter().map(|b| b.browser_index).collect();
        idxs.sort_unstable();
        assert_eq!(idxs, vec![0, 1, 2, 3], "browser slots are unique 0..=3");
        let by_agent: std::collections::BTreeMap<String, AgentBinding> = p
            .bindings
            .iter()
            .map(|b| (b.agent.clone(), b.clone()))
            .collect();
        assert_eq!(by_agent.len(), 4);
        // agent-a appears in wave 0 AND wave 2 — the plan has ONE
        // binding for it, so both waves resolve to the same browser.
        let waves = crate::spec::execution_waves(&team);
        assert_eq!(waves.len(), 3, "5 tasks, 3 waves");
        assert_eq!(waves[2], vec!["t5"]);
        assert!(waves[0].contains(&"t1".to_string()));
        assert!(waves[0].contains(&"t2".to_string()));
        // No two agents share a model key: four agents cover four
        // distinct (provider, model) pairs — four VRAM slots planned.
        let mut keys: Vec<(String, String)> = p
            .bindings
            .iter()
            .map(|b| (b.provider.clone(), b.model.clone()))
            .collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), 4, "four distinct model keys: {keys:?}");

        // ---- concurrent admission (real scheduler) ----
        let scheduler = std::sync::Arc::new(
            agent_runtime::slot_scheduler::SlotScheduler::new(
                agent_runtime::slot_scheduler::SlotSchedulerConfig {
                    max_concurrent_turns: 1,
                },
            )
            .expect("scheduler"),
        );
        let a = by_agent.get("agent-a").expect("a").clone();
        let b = by_agent.get("agent-b").expect("b").clone();
        let cand_a = agent_runtime::slot_scheduler::ModelCandidate {
            provider: a.provider.clone(),
            model_id: a.model.clone(),
        };
        let cand_b = agent_runtime::slot_scheduler::ModelCandidate {
            provider: b.provider.clone(),
            model_id: b.model.clone(),
        };
        let loaded = std::collections::HashSet::new();

        // Wave 0 CONCURRENTLY: distinct keys, budget 1 per key, so
        // both MUST admit without blocking each other.
        let s = scheduler.clone();
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log_a = log.clone();
        let loaded_a = loaded.clone();
        let cand_a2 = cand_a.clone();
        let ta = tokio::spawn(async move {
            let permit = s
                .try_acquire_among(std::slice::from_ref(&cand_a2), &loaded_a)
                .await
                .expect("agent-a admits immediately");
            log_a
                .lock()
                .expect("lock")
                .push(permit.slot().0.to_string());
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            drop(permit);
        });
        let s = scheduler.clone();
        let log_b = log.clone();
        let loaded_b = loaded.clone();
        let cand_b2 = cand_b.clone();
        let tb = tokio::spawn(async move {
            let permit = s
                .try_acquire_among(std::slice::from_ref(&cand_b2), &loaded_b)
                .await
                .expect("agent-b admits immediately");
            log_b
                .lock()
                .expect("lock")
                .push(permit.slot().0.to_string());
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            drop(permit);
        });
        let (ra, rb) = tokio::join!(ta, tb);
        ra.expect("task a joined");
        rb.expect("task b joined");
        {
            let log = log.lock().expect("lock");
            assert!(
                log.contains(&a.provider) && log.contains(&b.provider),
                "BOTH wave-0 agents admitted concurrently: {log:?}"
            );
        } // guard dropped before any further await

        // ---- same-key concurrency: defer, never double-admit ----
        // Two racing agents on agent-a's key: exactly ONE admits, the
        // other gets None — a permit is never shared.
        let (r1, r2) = tokio::join!(
            scheduler.try_acquire_among(std::slice::from_ref(&cand_a), &loaded),
            scheduler.try_acquire_among(std::slice::from_ref(&cand_a), &loaded),
        );
        let admitted = usize::from(r1.is_some()) + usize::from(r2.is_some());
        assert_eq!(admitted, 1, "same key: exactly one permit, one defer");
        drop(r1);
        drop(r2);

        // ---- RAII release -> a later agent re-admits ----
        let again = scheduler
            .try_acquire_among(std::slice::from_ref(&cand_a), &loaded)
            .await
            .expect("re-admitted after RAII release");
        assert_eq!(again.slot(), (a.provider.as_str(), a.model.as_str()));
    }

    #[test]
    fn plan_serializes_and_refuses_invalid_specs() {
        let t = four_agent_team();
        let json = serde_json::to_string(&p0(&t)).expect("serialize");
        let back: TeamSlotPlan = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, p0(&t));

        let mut bad = t.clone();
        bad.tasks[1].agent = "ghost".to_string();
        let err = plan(&bad).expect_err("invalid refused");
        assert!(err.to_string().contains("unknown agent"), "{err}");
    }

    fn p0(t: &TeamSpec) -> TeamSlotPlan {
        plan(t).expect("plan")
    }
}
