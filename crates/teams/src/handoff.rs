//! Artifact handoff ledger (PSD §3.6 / M3-06, ADR-039): produce/consume
//! as a pure state machine over the team's DAG contract.
//!
//! Rules, mechanically enforced:
//! - a task may produce only when it is RUNNING (the agent actually
//!   did the work), and only artifacts its spec says it produces;
//! - a task may consume only when the artifact is ALREADY produced and
//!   all of its DIRECT dependencies are COMPLETED — consuming an
//!   artifact whose producer has not finished is a refusal, not a
//!   stale read;
//! - every handoff is recorded (producer agent → consumer agent,
//!   artifact, content sha256, optional workspace file id) so the
//!   shared workspace carries provenance end to end.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Ready,
    Running,
    Completed,
    Failed,
}

/// Task status + spec facts the ledger needs, per task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFacts {
    pub id: String,
    pub agent: String,
    pub status: TaskStatus,
    pub depends_on: Vec<String>,
    pub produces: Vec<String>,
    pub consumes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProduceInput {
    pub artifact: String,
    /// sha256 of the artifact content (hex, lowercase) — what the
    /// consumer can verify after reading from the shared workspace.
    pub sha256: String,
    /// Workspace file id when the content lives in the shared
    /// workspace (provenance pointer); optional for inline artifacts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_file_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub artifact: String,
    pub from_agent: String,
    pub from_task: String,
    pub to_agent: String,
    pub to_task: String,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_file_id: Option<String>,
}

/// One produced artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProducedArtifact {
    pub name: String,
    pub task: String,
    pub agent: String,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_file_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum HandoffError {
    #[error("task '{task}' is not running (status {status:?}) — nothing may be produced yet")]
    NotRunning { task: String, status: TaskStatus },
    #[error("task '{task}' does not declare artifact '{artifact}' in its produces list")]
    NotDeclared { task: String, artifact: String },
    #[error("artifact '{artifact}' was already produced by task '{by}'")]
    AlreadyProduced { artifact: String, by: String },
    #[error("task '{task}' cannot consume '{artifact}': it is not produced yet")]
    NotProducedYet { task: String, artifact: String },
    #[error("task '{task}' cannot consume '{artifact}': dependency '{dep}' is not completed")]
    DependencyNotCompleted {
        task: String,
        artifact: String,
        dep: String,
    },
    #[error("task '{task}' does not declare artifact '{artifact}' in its consumes list")]
    ConsumeNotDeclared { task: String, artifact: String },
    #[error("task '{task}' was already completed; no further handoffs")]
    TaskClosed { task: String },
}

/// The pure ledger state (persisted as JSON by the storage layer).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArtifactLedger {
    /// Artifact name -> produced record.
    produced: BTreeMap<String, ProducedArtifact>,
    /// Handoff records in the order they happened.
    handoffs: Vec<HandoffRecord>,
    /// Completed task ids.
    completed: Vec<String>,
}

impl ArtifactLedger {
    pub fn produced(&self) -> impl Iterator<Item = &ProducedArtifact> {
        self.produced.values()
    }

    pub fn handoffs(&self) -> &[HandoffRecord] {
        &self.handoffs
    }

    pub fn is_completed(&self, task: &str) -> bool {
        self.completed.iter().any(|t| t == task)
    }

    /// Record a produce: the task must be RUNNING, the artifact must
    /// be declared, and must not exist yet. Returns the record.
    pub fn produce(
        &mut self,
        facts: &TaskFacts,
        input: ProduceInput,
    ) -> Result<ProducedArtifact, HandoffError> {
        if self.is_completed(&facts.id) {
            return Err(HandoffError::TaskClosed {
                task: facts.id.clone(),
            });
        }
        if !matches!(facts.status, TaskStatus::Running) {
            return Err(HandoffError::NotRunning {
                task: facts.id.clone(),
                status: facts.status.clone(),
            });
        }
        if !facts.produces.iter().any(|a| a == &input.artifact) {
            return Err(HandoffError::NotDeclared {
                task: facts.id.clone(),
                artifact: input.artifact.clone(),
            });
        }
        if let Some(existing) = self.produced.get(&input.artifact) {
            return Err(HandoffError::AlreadyProduced {
                artifact: input.artifact.clone(),
                by: existing.task.clone(),
            });
        }
        let rec = ProducedArtifact {
            name: input.artifact.clone(),
            task: facts.id.clone(),
            agent: facts.agent.clone(),
            sha256: input.sha256,
            workspace_file_id: input.workspace_file_id,
        };
        self.produced.insert(input.artifact, rec.clone());
        Ok(rec)
    }

    /// Mark a task completed (affects consume legality).
    pub fn mark_completed(&mut self, task: &str) {
        if !self.is_completed(task) {
            self.completed.push(task.to_string());
        }
    }

    /// Record a consume → a full handoff record. Requires the artifact
    /// produced, the consumer's DIRECT dependencies completed, and the
    /// consume declared in the consumer's spec. Consuming by the
    /// producer itself is allowed (self-use after production).
    pub fn consume(
        &mut self,
        facts: &TaskFacts,
        facts_by_id: &BTreeMap<String, TaskFacts>,
        artifact: &str,
    ) -> Result<HandoffRecord, HandoffError> {
        if self.is_completed(&facts.id) {
            return Err(HandoffError::TaskClosed {
                task: facts.id.clone(),
            });
        }
        if !facts.consumes.iter().any(|a| a == artifact) {
            return Err(HandoffError::ConsumeNotDeclared {
                task: facts.id.clone(),
                artifact: artifact.to_string(),
            });
        }
        let produced = self
            .produced
            .get(artifact)
            .ok_or_else(|| HandoffError::NotProducedYet {
                task: facts.id.clone(),
                artifact: artifact.to_string(),
            })?;
        for dep in &facts.depends_on {
            let dep_facts =
                facts_by_id
                    .get(dep)
                    .ok_or_else(|| HandoffError::DependencyNotCompleted {
                        task: facts.id.clone(),
                        artifact: artifact.to_string(),
                        dep: dep.clone(),
                    })?;
            if dep_facts.status != TaskStatus::Completed {
                return Err(HandoffError::DependencyNotCompleted {
                    task: facts.id.clone(),
                    artifact: artifact.to_string(),
                    dep: dep.clone(),
                });
            }
        }
        let rec = HandoffRecord {
            artifact: artifact.to_string(),
            from_agent: produced.agent.clone(),
            from_task: produced.task.clone(),
            to_agent: facts.agent.clone(),
            to_task: facts.id.clone(),
            sha256: produced.sha256.clone(),
            workspace_file_id: produced.workspace_file_id.clone(),
        };
        self.handoffs.push(rec.clone());
        Ok(rec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts(
        id: &str,
        agent: &str,
        status: TaskStatus,
        deps: &[&str],
        produces: &[&str],
        consumes: &[&str],
    ) -> TaskFacts {
        TaskFacts {
            id: id.to_string(),
            agent: agent.to_string(),
            status,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            produces: produces.iter().map(|s| s.to_string()).collect(),
            consumes: consumes.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn map(f: &[TaskFacts]) -> BTreeMap<String, TaskFacts> {
        f.iter().map(|x| (x.id.clone(), x.clone())).collect()
    }

    #[test]
    fn produce_requires_running_and_declaration_then_consume_completes_the_handoff() {
        let scrape = facts(
            "scrape",
            "scout",
            TaskStatus::Running,
            &[],
            &["raw-leads"],
            &[],
        );
        let clean = facts(
            "clean",
            "scout",
            TaskStatus::Ready,
            &["scrape"],
            &["leads"],
            &["raw-leads"],
        );
        let mut by = map(&[scrape.clone(), clean.clone()]);
        let mut ledger = ArtifactLedger::default();

        // Not running → refused.
        let mut clean_not_running = clean.clone();
        clean_not_running.status = TaskStatus::Ready;
        assert!(matches!(
            ledger.produce(
                &clean_not_running,
                ProduceInput {
                    artifact: "leads".to_string(),
                    sha256: "aa".to_string(),
                    workspace_file_id: None,
                }
            ),
            Err(HandoffError::NotRunning { .. })
        ));

        // Undeclared artifact → refused.
        assert!(matches!(
            ledger.produce(
                &scrape,
                ProduceInput {
                    artifact: "mystery".to_string(),
                    sha256: "aa".to_string(),
                    workspace_file_id: None,
                }
            ),
            Err(HandoffError::NotDeclared { .. })
        ));

        // The real produce lands with provenance.
        let rec = ledger
            .produce(
                &scrape,
                ProduceInput {
                    artifact: "raw-leads".to_string(),
                    sha256: "deadbeef".to_string(),
                    workspace_file_id: Some("wsf-1".to_string()),
                },
            )
            .expect("produce");
        assert_eq!(rec.agent, "scout");
        assert_eq!(rec.sha256, "deadbeef");

        // Consume BEFORE the producer completes → refused.
        let err = ledger
            .consume(&clean, &by, "raw-leads")
            .expect_err("deps not done");
        assert!(
            matches!(err, HandoffError::DependencyNotCompleted { .. }),
            "{err}"
        );

        // Producer completes → consume now legal and recorded.
        ledger.mark_completed("scrape");
        by.get_mut("scrape").unwrap().status = TaskStatus::Completed;
        let handoff = ledger.consume(&clean, &by, "raw-leads").expect("consume");
        assert_eq!(handoff.from_agent, "scout");
        assert_eq!(handoff.to_agent, "scout");
        assert_eq!(handoff.sha256, "deadbeef");
        assert_eq!(handoff.workspace_file_id.as_deref(), Some("wsf-1"));
        assert_eq!(ledger.handoffs().len(), 1);
    }

    #[test]
    fn cross_agent_handoff_carries_both_agents_and_double_produce_refuses() {
        let writer = facts(
            "draft",
            "writer",
            TaskStatus::Running,
            &["clean"],
            &["draft"],
            &["leads"],
        );
        let mut by = map(&[
            facts("clean", "scout", TaskStatus::Running, &[], &["leads"], &[]),
            writer.clone(),
        ]);
        let mut ledger = ArtifactLedger::default();

        // clean produces leads WHILE running; double-produce refused.
        ledger
            .produce(
                &by["clean"],
                ProduceInput {
                    artifact: "leads".to_string(),
                    sha256: "11".to_string(),
                    workspace_file_id: None,
                },
            )
            .expect("first");
        assert!(matches!(
            ledger.produce(
                &by["clean"],
                ProduceInput {
                    artifact: "leads".to_string(),
                    sha256: "11".to_string(),
                    workspace_file_id: None,
                }
            ),
            Err(HandoffError::AlreadyProduced { .. })
        ));

        // clean completes (ledger + caller facts agree), THEN the
        // writer may consume — cross-agent handoff scout → writer.
        ledger.mark_completed("clean");
        by.get_mut("clean").unwrap().status = TaskStatus::Completed;
        let h = ledger.consume(&writer, &by, "leads").expect("consume");
        assert_eq!(h.from_agent, "scout");
        assert_eq!(h.to_agent, "writer");

        // Writer's own produce, then the ledger closes on completion.
        ledger
            .produce(
                &writer,
                ProduceInput {
                    artifact: "draft".to_string(),
                    sha256: "22".to_string(),
                    workspace_file_id: None,
                },
            )
            .expect("produce draft");
        ledger.mark_completed("draft");
        by.get_mut("draft").unwrap().status = TaskStatus::Completed;
        assert!(matches!(
            ledger.consume(&writer, &by, "leads"),
            Err(HandoffError::TaskClosed { .. })
        ));
    }

    #[test]
    fn undeclared_consume_and_not_yet_produced_are_distinct_refusals() {
        let f = facts("t", "a", TaskStatus::Running, &[], &[], &["known"]);
        let mut by = map(std::slice::from_ref(&f));
        let mut ledger = ArtifactLedger::default();
        // Declared but never produced.
        assert!(matches!(
            ledger.consume(&f, &by, "known"),
            Err(HandoffError::NotProducedYet { .. })
        ));
        // Undeclared entirely.
        assert!(matches!(
            ledger.consume(&f, &by, "unknown-artifact"),
            Err(HandoffError::ConsumeNotDeclared { .. })
        ));
        let _ = &mut by;
    }

    #[test]
    fn ledger_serializes_losslessly() {
        let mut ledger = ArtifactLedger::default();
        let f = facts("p", "a", TaskStatus::Running, &[], &["art"], &[]);
        ledger
            .produce(
                &f,
                ProduceInput {
                    artifact: "art".to_string(),
                    sha256: "ab".repeat(32),
                    workspace_file_id: Some("wsf-9".to_string()),
                },
            )
            .expect("produce");
        let json = serde_json::to_string(&ledger).expect("serialize");
        let back: ArtifactLedger = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, ledger);
        // The API can render handoffs directly.
        let view = serde_json::to_value(serde_json::json!({
            "handoffs": ledger.handoffs(),
            "produced": ledger.produced().cloned().collect::<Vec<_>>(),
        }))
        .expect("view");
        assert_eq!(view["produced"][0]["name"], "art");
    }

    #[test]
    fn produce_after_completion_is_refused() {
        let mut ledger = ArtifactLedger::default();
        ledger.mark_completed("done");
        let f = facts("done", "a", TaskStatus::Completed, &[], &["x"], &[]);
        assert!(matches!(
            ledger.produce(
                &f,
                ProduceInput {
                    artifact: "x".to_string(),
                    sha256: "aa".to_string(),
                    workspace_file_id: None,
                }
            ),
            Err(HandoffError::TaskClosed { .. })
        ));
    }

    #[test]
    fn json_shapes_are_the_wire_contract() {
        let f = facts("p", "a", TaskStatus::Running, &[], &["art"], &[]);
        let mut ledger = ArtifactLedger::default();
        ledger
            .produce(
                &f,
                ProduceInput {
                    artifact: "art".to_string(),
                    sha256: "ab".repeat(32),
                    workspace_file_id: Some("wsf-1".to_string()),
                },
            )
            .expect("produce");
        let v = serde_json::to_value(&ledger).expect("json");
        assert_eq!(v["produced"]["art"]["agent"], "a");
        assert_eq!(v["produced"]["art"]["workspace_file_id"], "wsf-1");
        let shape = json!({"task":"t","status":"running"});
        let st: TaskStatus = serde_json::from_value(shape["status"].clone()).expect("status");
        assert_eq!(st, TaskStatus::Running);
    }
}
