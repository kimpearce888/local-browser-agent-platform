//! Team spec: named agents + named tasks + a VERIFIED DAG (PSD §3.6 /
//! M3-06, ADR-039).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One named agent. `name` is the identity inside the team (unique);
/// `provider`/`model` are the slot-scheduler candidates this agent's
/// turns will request (PSD §3.2 GPU/VRAM admission control).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSpec {
    pub name: String,
    #[serde(default)]
    pub role: String,
    pub provider: String,
    pub model: String,
}

/// One task. `agent` names the agent that runs it; `depends_on` are
/// task ids that must COMPLETE first; `produces`/`consumes` are
/// artifact names — the handoff contract the ledger enforces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: String,
    pub agent: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub produces: Vec<String>,
    #[serde(default)]
    pub consumes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSpec {
    pub name: String,
    pub agents: Vec<AgentSpec>,
    pub tasks: Vec<TaskSpec>,
}

#[derive(Debug, thiserror::Error)]
pub enum DagError {
    #[error("team spec invalid: {0}")]
    Invalid(String),
    #[error("cycle detected involving: {0}")]
    Cycle(String),
}

fn trim(s: &str) -> String {
    s.trim().to_string()
}

/// Validate a team spec. Returns ALL problems, not just the first —
/// a team author deserves the complete list (same rule as the
/// workflow engine, ADR-038).
pub fn validate(team: &TeamSpec) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let name = team.name.trim();
    if name.is_empty() {
        errors.push("team name must be non-empty".to_string());
    }
    if team.agents.is_empty() {
        errors.push("at least one agent is required".to_string());
    }
    if team.tasks.is_empty() {
        errors.push("at least one task is required".to_string());
    }
    let mut agents = BTreeSet::new();
    for a in &team.agents {
        let n = trim(&a.name);
        if n.is_empty() {
            errors.push("agent name must be non-empty".to_string());
        } else if !agents.insert(n.clone()) {
            errors.push(format!("duplicate agent name '{n}'"));
        }
        if trim(&a.provider).is_empty() || trim(&a.model).is_empty() {
            errors.push(format!(
                "agent '{n}': provider and model are required (slot scheduler candidates)"
            ));
        }
    }
    let mut tasks = BTreeSet::new();
    for t in &team.tasks {
        let id = trim(&t.id);
        if id.is_empty() {
            errors.push("task id must be non-empty".to_string());
        } else if !tasks.insert(id.clone()) {
            errors.push(format!("duplicate task id '{id}'"));
        }
        let agent = trim(&t.agent);
        if agent.is_empty() {
            errors.push(format!("task '{id}': agent is required"));
        } else if !agents.contains(&agent) {
            errors.push(format!("task '{id}': references unknown agent '{agent}'"));
        }
    }
    for t in &team.tasks {
        for dep in &t.depends_on {
            let d = trim(dep);
            if d == trim(&t.id) {
                errors.push(format!("task '{}': self-dependency", t.id));
            } else if !tasks.contains(&d) {
                errors.push(format!("task '{}': depends on unknown task '{d}'", t.id));
            }
        }
    }
    // Artifact contract: every consumed artifact has exactly ONE
    // producer, and that producer lies in the consumer's transitive
    // dependency closure.
    let mut producer_of: BTreeMap<String, String> = BTreeMap::new();
    for t in &team.tasks {
        for art in &t.produces {
            let a = trim(art);
            if a.is_empty() {
                errors.push(format!("task '{}': produces empty artifact name", t.id));
                continue;
            }
            if let Some(first) = producer_of.get(&a) {
                errors.push(format!(
                    "artifact '{a}' has two producers ('{first}' and '{}')",
                    t.id
                ));
            } else {
                producer_of.insert(a, t.id.clone());
            }
        }
    }
    // Dependency closure per task (only over KNOWN deps; unknown ones
    // already reported above).
    let deps_map: BTreeMap<&str, Vec<&str>> = team
        .tasks
        .iter()
        .map(|t| {
            (
                t.id.as_str(),
                t.depends_on.iter().map(|s| s.as_str()).collect(),
            )
        })
        .collect();
    fn closure<'a>(
        id: &'a str,
        deps_map: &BTreeMap<&'a str, Vec<&'a str>>,
        seen: &mut BTreeSet<&'a str>,
    ) {
        if let Some(deps) = deps_map.get(id) {
            for d in deps {
                if seen.insert(d) {
                    closure(d, deps_map, seen);
                }
            }
        }
    }
    for t in &team.tasks {
        let mut seen = BTreeSet::new();
        closure(t.id.as_str(), &deps_map, &mut seen);
        for art in &t.consumes {
            let a = trim(art);
            if a.is_empty() {
                errors.push(format!("task '{}': consumes empty artifact name", t.id));
                continue;
            }
            match producer_of.get(a.as_str()) {
                None => errors.push(format!(
                    "task '{}': consumes artifact '{a}' that nobody produces",
                    t.id
                )),
                Some(p) => {
                    if !seen.contains(p.as_str()) {
                        errors.push(format!(
                            "task '{}': consumes artifact '{a}' from task '{p}' which is not in its dependency closure",
                            t.id
                        ));
                    }
                }
            }
        }
    }
    // Cycle detection (Kahn) — over known-only edges so the report is
    // stable even when other errors exist.
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in &team.tasks {
        indegree.entry(t.id.as_str()).or_insert(0);
        for d in &t.depends_on {
            if tasks.contains(d.as_str()) {
                *indegree.entry(t.id.as_str()).or_insert(0) += 1;
                dependents
                    .entry(d.as_str())
                    .or_default()
                    .push(t.id.as_str());
            }
        }
    }
    let mut ready: Vec<&str> = indegree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut settled = 0usize;
    while let Some(id) = ready.pop() {
        settled += 1;
        for dep in dependents.get(id).into_iter().flatten() {
            let e = indegree.get_mut(dep).expect("registered");
            *e -= 1;
            if *e == 0 {
                ready.push(dep);
            }
        }
    }
    if settled != team.tasks.len() {
        let stuck: Vec<&str> = indegree
            .iter()
            .filter(|(_, &deg)| deg > 0)
            .map(|(id, _)| *id)
            .collect();
        errors.push(format!(
            "dependency cycle detected involving tasks: {}",
            stuck.join(", ")
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Topological WAVES: wave 0 = no dependencies; wave k = tasks whose
/// dependencies all settled in waves < k. Tasks in one wave may run
/// concurrently — the slot scheduler admits them per agent model.
/// Only call on a VALIDATED spec (cycles make waves impossible; a
/// cyclic spec returns an empty plan, and validate() is the contract).
pub fn execution_waves(team: &TeamSpec) -> Vec<Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in &team.tasks {
        indegree.insert(t.id.as_str(), t.depends_on.len());
        for d in &t.depends_on {
            dependents
                .entry(d.as_str())
                .or_default()
                .push(t.id.as_str());
        }
    }
    let mut waves: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<&str> = indegree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut done = 0usize;
    while !current.is_empty() {
        current.sort_unstable();
        done += current.len();
        waves.push(current.iter().map(|s| s.to_string()).collect());
        let mut next: Vec<&str> = Vec::new();
        for id in &current {
            for dep in dependents.get(id).into_iter().flatten() {
                let e = indegree.get_mut(dep).expect("registered");
                *e -= 1;
                if *e == 0 {
                    next.push(dep);
                }
            }
        }
        current = next;
    }
    if done != team.tasks.len() {
        // Cyclic spec: no honest wave plan exists — return empty (the
        // caller was required to validate() first).
        return Vec::new();
    }
    waves
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn team_from(v: serde_json::Value) -> TeamSpec {
        serde_json::from_value(v).expect("spec json")
    }

    fn scout_team() -> TeamSpec {
        team_from(json!({
            "name": "acme-scout",
            "agents": [
                {"name": "scout", "role": "research", "provider": "lm_studio", "model": "qwen3-8b"},
                {"name": "writer", "role": "author", "provider": "lm_studio", "model": "qwen3-32b"},
                {"name": "auditor", "role": "review", "provider": "ollama", "model": "llama3.1-8b"}
            ],
            "tasks": [
                {"id": "scrape", "agent": "scout", "produces": ["raw-leads"]},
                {"id": "clean", "agent": "scout", "depends_on": ["scrape"], "consumes": ["raw-leads"], "produces": ["leads"]},
                {"id": "draft", "agent": "writer", "depends_on": ["clean"], "consumes": ["leads"], "produces": ["draft"]},
                {"id": "review", "agent": "auditor", "depends_on": ["draft"], "consumes": ["draft"]}
            ],
        }))
    }

    #[test]
    fn valid_team_passes_and_waves_are_topological() {
        let t = scout_team();
        validate(&t).expect("valid");
        let waves = execution_waves(&t);
        assert_eq!(
            waves,
            vec![
                vec!["scrape".to_string()],
                vec!["clean".to_string()],
                vec!["draft".to_string()],
                vec!["review".to_string()],
            ]
        );

        // Diamond: wave 1 holds BOTH branches together.
        let diamond = team_from(json!({
            "name": "d",
            "agents": [
                {"name": "a", "provider": "p", "model": "m"},
                {"name": "b", "provider": "p", "model": "m2"},
                {"name": "c", "provider": "p", "model": "m3"},
                {"name": "d", "provider": "p", "model": "m4"}
            ],
            "tasks": [
                {"id": "top", "agent": "a", "produces": ["t1"]},
                {"id": "left", "agent": "b", "depends_on": ["top"], "consumes": ["t1"]},
                {"id": "right", "agent": "c", "depends_on": ["top"], "consumes": ["t1"]},
                {"id": "join", "agent": "d", "depends_on": ["left", "right"]}
            ],
        }));
        validate(&diamond).expect("valid");
        assert_eq!(
            execution_waves(&diamond),
            vec![
                vec!["top".to_string()],
                vec!["left".to_string(), "right".to_string()],
                vec!["join".to_string()],
            ]
        );
    }

    #[test]
    fn validation_reports_every_problem_at_once() {
        let bad = team_from(json!({
            "name": " ",
            "agents": [
                {"name": "dup", "provider": "p", "model": "m"},
                {"name": "dup", "provider": "p", "model": "m"},
                {"name": "", "provider": "", "model": ""}
            ],
            "tasks": [
                {"id": "t1", "agent": "ghost"},
                {"id": "t1", "agent": "dup", "depends_on": ["t1"]},
                {"id": "t2", "agent": "dup", "depends_on": ["unknown"], "consumes": ["nothing"]},
                {"id": "t3", "agent": "dup", "depends_on": ["t3"]}
            ],
        }));
        let errors = validate(&bad).expect_err("invalid");
        assert!(errors.iter().any(|e| e.contains("team name")), "{errors:?}");
        assert!(
            errors.iter().any(|e| e.contains("duplicate agent name")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("provider and model")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("unknown agent 'ghost'")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("duplicate task id")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("unknown task 'unknown'")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("nobody produces")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("self-dependency")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("cycle detected")),
            "{errors:?}"
        );
    }

    #[test]
    fn artifact_contract_enforces_closure_and_single_producer() {
        // Consumer without its producer in the dependency closure.
        let t = team_from(json!({
            "name": "x",
            "agents": [
                {"name": "a", "provider": "p", "model": "m"},
                {"name": "b", "provider": "p", "model": "m"}
            ],
            "tasks": [
                {"id": "produce", "agent": "a", "produces": ["art"]},
                {"id": "consume", "agent": "b", "consumes": ["art"]}
            ],
        }));
        let errors = validate(&t).expect_err("closure violation");
        assert!(
            errors.iter().any(|e| e.contains("dependency closure")),
            "{errors:?}"
        );

        // Two producers for one artifact.
        let t = team_from(json!({
            "name": "x",
            "agents": [
                {"name": "a", "provider": "p", "model": "m"},
                {"name": "b", "provider": "p", "model": "m"}
            ],
            "tasks": [
                {"id": "p1", "agent": "a", "produces": ["art"]},
                {"id": "p2", "agent": "b", "produces": ["art"]}
            ],
        }));
        let errors = validate(&t).expect_err("two producers");
        assert!(
            errors.iter().any(|e| e.contains("two producers")),
            "{errors:?}"
        );
    }

    #[test]
    fn cyclic_team_never_produces_waves() {
        let t = team_from(json!({
            "name": "loop",
            "agents": [{"name": "a", "provider": "p", "model": "m"}],
            "tasks": [
                {"id": "x", "agent": "a", "depends_on": ["y"]},
                {"id": "y", "agent": "a", "depends_on": ["z"]},
                {"id": "z", "agent": "a", "depends_on": ["x"]}
            ],
        }));
        assert!(validate(&t).is_err());
        // Contract: waves on an invalid spec is an empty plan, never a
        // hang or a wrong partial order.
        assert!(execution_waves(&t).is_empty());
    }

    #[test]
    fn spec_roundtrips_through_json() {
        let t = scout_team();
        let json = serde_json::to_string(&t).expect("serialize");
        let back: TeamSpec = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, t);
    }
}
