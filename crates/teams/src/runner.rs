//! Team task runner (PSD §3.6 / M3-07, ADR-040): what actually
//! executes a team task's turn and reports the artifacts it produced.
//!
//! The contract is the handoff ledger's produce input: a successful
//! run returns one `ProduceInput` per artifact the task declares, each
//! with the sha256 of the real content (and the workspace file id when
//! the content lives in the shared workspace). A failure returns the
//! error message verbatim — the tick records it as the task's failure
//! reason. The engine never invents artifacts: a runner that produces
//! a name the task doesn't declare is refused by the ledger.

use serde::{Deserialize, Serialize};

use crate::handoff::ProduceInput;

/// What executes team task turns. Tests inject deterministic runners;
/// the API layer wires the host-worker runner (LLM + browser).
pub trait TaskRunner {
    fn run_task(
        &self,
        task_id: &str,
        agent: &str,
        produces: &[String],
    ) -> Result<Vec<ProduceInput>, String>;
}

/// Result of one tick for one task: the task ran, or was deferred
/// (no slot available), or failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RunOutcome {
    /// The turn ran and produced artifacts (ledger verified).
    Completed {
        task: String,
        artifacts: Vec<String>,
    },
    /// No VRAM slot was free for this agent's model — the task stays
    /// ready and a later tick retries. NEVER counted as failure.
    Deferred { task: String, reason: String },
    /// The turn ran and failed; the message is the runner's verbatim.
    Failed { task: String, reason: String },
}

/// One tick's summary, serializable straight into the API response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRunnerReport {
    pub outcomes: Vec<RunOutcome>,
}

impl TaskRunnerReport {
    pub fn push(&mut self, outcome: RunOutcome) {
        self.outcomes.push(outcome);
    }

    pub fn completed(&self) -> impl Iterator<Item = &RunOutcome> {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, RunOutcome::Completed { .. }))
    }

    pub fn deferred(&self) -> impl Iterator<Item = &RunOutcome> {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, RunOutcome::Deferred { .. }))
    }

    pub fn failed(&self) -> impl Iterator<Item = &RunOutcome> {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, RunOutcome::Failed { .. }))
    }
}

/// A runner that always fails with the given message — the honest
/// default when no host worker is configured for the team's turns.
pub struct UnavailableTaskRunner {
    pub reason: String,
}

impl TaskRunner for UnavailableTaskRunner {
    fn run_task(
        &self,
        _task_id: &str,
        _agent: &str,
        _produces: &[String],
    ) -> Result<Vec<ProduceInput>, String> {
        Err(self.reason.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    type ScriptMap = std::collections::BTreeMap<String, Result<Vec<(String, String)>, String>>;

    struct ScriptedRunner {
        results: Mutex<ScriptMap>,
    }

    impl TaskRunner for ScriptedRunner {
        fn run_task(
            &self,
            task_id: &str,
            _agent: &str,
            _produces: &[String],
        ) -> Result<Vec<ProduceInput>, String> {
            let mut map = self.results.lock().expect("lock");
            match map.remove(task_id) {
                Some(Ok(arts)) => Ok(arts
                    .into_iter()
                    .map(|(artifact, sha)| ProduceInput {
                        artifact,
                        sha256: sha,
                        workspace_file_id: None,
                    })
                    .collect()),
                Some(Err(e)) => Err(e),
                None => Err(format!("no script for task '{task_id}'")),
            }
        }
    }

    #[test]
    fn report_partitions_completed_deferred_and_failed() {
        let mut report = TaskRunnerReport::default();
        report.push(RunOutcome::Completed {
            task: "scrape".to_string(),
            artifacts: vec!["raw-leads".to_string()],
        });
        report.push(RunOutcome::Deferred {
            task: "draft".to_string(),
            reason: "lm_studio:qwen3-32b saturated".to_string(),
        });
        report.push(RunOutcome::Failed {
            task: "review".to_string(),
            reason: "gateway timeout".to_string(),
        });
        assert_eq!(report.completed().count(), 1);
        assert_eq!(report.deferred().count(), 1);
        assert_eq!(report.failed().count(), 1);
        // Wire shape: the API can render it directly.
        let v = serde_json::to_value(&report).expect("json");
        assert_eq!(v["outcomes"][0]["kind"], "completed");
        assert_eq!(v["outcomes"][1]["kind"], "deferred");
        assert_eq!(v["outcomes"][2]["reason"], "gateway timeout");
    }

    #[test]
    fn scripted_runner_yields_declared_artifacts_and_verbatim_errors() {
        let mut scripts = std::collections::BTreeMap::new();
        scripts.insert(
            "scrape".to_string(),
            Ok(vec![("raw-leads".to_string(), "c0ffee".to_string())]),
        );
        scripts.insert(
            "draft".to_string(),
            Err("browser crash: renderer gone".to_string()),
        );
        let runner = ScriptedRunner {
            results: Mutex::new(scripts),
        };
        let scrape = runner
            .run_task("scrape", "scout", &["raw-leads".to_string()])
            .expect("ok");
        assert_eq!(scrape.len(), 1);
        assert_eq!(scrape[0].artifact, "raw-leads");
        assert_eq!(scrape[0].sha256, "c0ffee");
        let err = runner.run_task("draft", "writer", &[]).expect_err("fail");
        assert_eq!(err, "browser crash: renderer gone", "verbatim");
        // A task with no script is an error too.
        assert!(runner.run_task("ghost", "writer", &[]).is_err());
        let _ = json!({});
    }
}
