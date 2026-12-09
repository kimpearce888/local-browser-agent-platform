//! Team persistence (PSD §3.6 / M3-06, ADR-039): validated specs,
//! per-task execution rows, and the artifact handoff ledger rows.
//!
//! A team spec is validated by the `teams` crate BEFORE insert — a
//! cyclic or contract-violating spec never reaches SQLite. Task rows
//! carry the wave they belong to (from `execution_waves`), their
//! status, and the caller-provided facts; artifact rows mirror the
//! `ArtifactLedger` state (produced + handoff records) so the audit
//! trail is queryable per team.
//!
//! PITFALL (memory #15a): Db's mutex is NON-reentrant — every method
//! completes its reads inside the SAME `with_conn` guard; calling
//! another store method inside the guard deadlocks (re-caught twice
//! now: M3-04 and M3-05).

use rusqlite::OptionalExtension;

use teams::handoff::{
    ArtifactLedger, HandoffError, ProduceInput, ProducedArtifact, TaskFacts, TaskStatus,
};
use teams::spec::{execution_waves, validate, TeamSpec};

use crate::engine::{Db, StorageError};

fn storage_err(e: impl std::fmt::Display, what: &str) -> StorageError {
    StorageError::Invariant(format!("{what}: {e}"))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TeamRow {
    pub id: String,
    pub name: String,
    pub spec_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TeamTaskRow {
    pub id: String,
    pub team_id: String,
    pub task_id: String,
    pub agent_name: String,
    pub wave: i64,
    pub status: String,
    pub depends_json: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TeamArtifactRow {
    pub id: String,
    pub team_id: String,
    pub artifact: String,
    pub producer_task: String,
    pub producer_agent: String,
    pub consumer_task: Option<String>,
    pub consumer_agent: Option<String>,
    pub sha256: String,
    pub workspace_file_id: Option<String>,
    pub kind: String, // produced | handoff
    pub created_at: String,
}

fn team_row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamRow> {
    Ok(TeamRow {
        id: row.get("id")?,
        name: row.get("name")?,
        spec_json: row.get("spec_json")?,
        created_at: row.get("created_at")?,
    })
}

fn task_row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamTaskRow> {
    Ok(TeamTaskRow {
        id: row.get("id")?,
        team_id: row.get("team_id")?,
        task_id: row.get("task_id")?,
        agent_name: row.get("agent_name")?,
        wave: row.get("wave")?,
        status: row.get("status")?,
        depends_json: row.get("depends_json")?,
        updated_at: row.get("updated_at")?,
    })
}

fn artifact_row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamArtifactRow> {
    Ok(TeamArtifactRow {
        id: row.get("id")?,
        team_id: row.get("team_id")?,
        artifact: row.get("artifact")?,
        producer_task: row.get("producer_task")?,
        producer_agent: row.get("producer_agent")?,
        consumer_task: row.get("consumer_task")?,
        consumer_agent: row.get("consumer_agent")?,
        sha256: row.get("sha256")?,
        workspace_file_id: row.get("workspace_file_id")?,
        kind: row.get("kind")?,
        created_at: row.get("created_at")?,
    })
}

pub struct TeamStore;

impl TeamStore {
    /// Create a team. The spec MUST pass the teams validator — cycles,
    /// duplicate names, contract violations never persist.
    pub fn create(db: &Db, id: &str, spec: &TeamSpec) -> Result<TeamRow, StorageError> {
        validate(spec).map_err(|errors| {
            StorageError::Invariant(format!("invalid team spec: {}", errors.join("; ")))
        })?;
        let now = chrono::Utc::now().to_rfc3339();
        let spec_json =
            serde_json::to_string(spec).map_err(|e| storage_err(e, "spec serialization"))?;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO teams (id, name, spec_json, created_at) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![id, spec.name, spec_json, now],
            )
            .map_err(|e| storage_err(e, "team insert"))?;
            conn.query_row(
                "SELECT id, name, spec_json, created_at FROM teams WHERE id = ?1",
                [id],
                team_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "team readback"))?
            .ok_or_else(|| StorageError::Invariant("team row vanished".to_string()))
        })
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<TeamRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, spec_json, created_at FROM teams WHERE id = ?1",
                [id],
                team_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "team get"))
        })
    }

    /// M9-02: every team in creation order — the control-plane list
    /// surface (GET /api/v4/teams) has no other way to discover ids.
    pub fn list(db: &Db) -> Result<Vec<TeamRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, spec_json, created_at FROM teams ORDER BY created_at, id",
                )
                .map_err(|e| storage_err(e, "teams list prepare"))?;
            let rows = stmt
                .query_map([], team_row_from)
                .map_err(|e| storage_err(e, "teams list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "teams list read"))?;
            Ok(rows)
        })
    }

    pub fn spec_of(row: &TeamRow) -> Result<TeamSpec, StorageError> {
        serde_json::from_str(&row.spec_json).map_err(|e| storage_err(e, "spec deserialization"))
    }

    pub fn delete(db: &Db, id: &str) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            let n = conn
                .execute("DELETE FROM teams WHERE id = ?1", [id])
                .map_err(|e| storage_err(e, "team delete"))?;
            Ok(n == 1)
        })
    }
}

pub struct TeamTaskStore;

impl TeamTaskStore {
    /// Instantiate execution rows from a VALIDATED spec, one per task,
    /// wave numbers from `execution_waves`, all pending.
    pub fn instantiate(
        db: &Db,
        team_id: &str,
        spec: &TeamSpec,
    ) -> Result<Vec<TeamTaskRow>, StorageError> {
        validate(spec).map_err(|errors| {
            StorageError::Invariant(format!("invalid team spec: {}", errors.join("; ")))
        })?;
        let waves = execution_waves(spec);
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            for (wave, tasks) in waves.iter().enumerate() {
                for tid in tasks {
                    let t = spec.tasks.iter().find(|t| t.id == *tid).ok_or_else(|| {
                        StorageError::Invariant("task vanished from spec".to_string())
                    })?;
                    conn.execute(
                        "INSERT INTO team_tasks (id, team_id, task_id, agent_name, wave, status,
                            depends_json, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)",
                        rusqlite::params![
                            format!("ttk-{}", uuid::Uuid::now_v7()),
                            team_id,
                            tid,
                            t.agent,
                            wave as i64,
                            serde_json::to_string(&t.depends_on)
                                .map_err(|e| storage_err(e, "depends serialization"))?,
                            now
                        ],
                    )
                    .map_err(|e| storage_err(e, "team task insert"))?;
                }
            }
            let mut stmt = conn
                .prepare(
                    "SELECT id, team_id, task_id, agent_name, wave, status, depends_json, updated_at
                     FROM team_tasks WHERE team_id = ?1 ORDER BY wave, task_id",
                )
                .map_err(|e| storage_err(e, "team tasks prepare"))?;
            let rows = stmt
                .query_map([team_id], task_row_from)
                .map_err(|e| storage_err(e, "team tasks query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "team tasks read"))?;
            Ok(rows)
        })
    }

    pub fn list_for_team(db: &Db, team_id: &str) -> Result<Vec<TeamTaskRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, team_id, task_id, agent_name, wave, status, depends_json, updated_at
                     FROM team_tasks WHERE team_id = ?1 ORDER BY wave, task_id",
                )
                .map_err(|e| storage_err(e, "team tasks list prepare"))?;
            let rows = stmt
                .query_map([team_id], task_row_from)
                .map_err(|e| storage_err(e, "team tasks list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "team tasks list read"))?;
            Ok(rows)
        })
    }

    fn set_status(db: &Db, id: &str, status: &str) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            let n = conn
                .execute(
                    "UPDATE team_tasks SET status = ?2, updated_at = ?3 WHERE id = ?1",
                    rusqlite::params![id, status, chrono::Utc::now().to_rfc3339()],
                )
                .map_err(|e| storage_err(e, "team task status"))?;
            Ok(n == 1)
        })
    }

    pub fn start(db: &Db, id: &str) -> Result<bool, StorageError> {
        Self::set_status(db, id, "running")
    }

    pub fn complete(db: &Db, id: &str) -> Result<bool, StorageError> {
        Self::set_status(db, id, "completed")
    }

    pub fn fail(db: &Db, id: &str) -> Result<bool, StorageError> {
        Self::set_status(db, id, "failed")
    }

    /// Advance: every pending task whose DIRECT dependencies are all
    /// completed becomes ready. Returns the task_ids flipped.
    pub fn advance(db: &Db, team_id: &str) -> Result<Vec<String>, StorageError> {
        let rows = Self::list_for_team(db, team_id)?;
        let status_of: std::collections::BTreeMap<String, String> = rows
            .iter()
            .map(|r| (r.task_id.clone(), r.status.clone()))
            .collect();
        let mut flipped = Vec::new();
        for r in &rows {
            if r.status != "pending" {
                continue;
            }
            let deps: Vec<String> = serde_json::from_str(&r.depends_json)
                .map_err(|e| storage_err(e, "depends deserialization"))?;
            if deps
                .iter()
                .all(|d| status_of.get(d).map(|s| s.as_str()) == Some("completed"))
                && Self::set_status(db, &r.id, "ready")?
            {
                flipped.push(r.task_id.clone());
            }
        }
        Ok(flipped)
    }
}

pub struct TeamArtifactStore;

impl TeamArtifactStore {
    /// Record a produce from the ledger (kind = produced).
    pub fn record_produce(
        db: &Db,
        id: &str,
        team_id: &str,
        rec: &ProducedArtifact,
    ) -> Result<TeamArtifactRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO team_artifacts (id, team_id, artifact, producer_task, producer_agent,
                    consumer_task, consumer_agent, sha256, workspace_file_id, kind, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, ?7, 'produced', ?8)",
                rusqlite::params![
                    id,
                    team_id,
                    rec.name,
                    rec.task,
                    rec.agent,
                    rec.sha256,
                    rec.workspace_file_id,
                    now
                ],
            )
            .map_err(|e| storage_err(e, "artifact produce insert"))?;
            conn.query_row(
                "SELECT id, team_id, artifact, producer_task, producer_agent, consumer_task,
                        consumer_agent, sha256, workspace_file_id, kind, created_at
                 FROM team_artifacts WHERE id = ?1",
                [id],
                artifact_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "artifact readback"))?
            .ok_or_else(|| StorageError::Invariant("artifact row vanished".to_string()))
        })
    }

    /// Record a handoff from the ledger (kind = handoff).
    pub fn record_handoff(
        db: &Db,
        id: &str,
        team_id: &str,
        rec: &teams::handoff::HandoffRecord,
    ) -> Result<TeamArtifactRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO team_artifacts (id, team_id, artifact, producer_task, producer_agent,
                    consumer_task, consumer_agent, sha256, workspace_file_id, kind, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'handoff', ?10)",
                rusqlite::params![
                    id,
                    team_id,
                    rec.artifact,
                    rec.from_task,
                    rec.from_agent,
                    rec.to_task,
                    rec.to_agent,
                    rec.sha256,
                    rec.workspace_file_id,
                    now
                ],
            )
            .map_err(|e| storage_err(e, "handoff insert"))?;
            conn.query_row(
                "SELECT id, team_id, artifact, producer_task, producer_agent, consumer_task,
                        consumer_agent, sha256, workspace_file_id, kind, created_at
                 FROM team_artifacts WHERE id = ?1",
                [id],
                artifact_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "handoff readback"))?
            .ok_or_else(|| StorageError::Invariant("handoff row vanished".to_string()))
        })
    }

    pub fn list_for_team(db: &Db, team_id: &str) -> Result<Vec<TeamArtifactRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, team_id, artifact, producer_task, producer_agent, consumer_task,
                            consumer_agent, sha256, workspace_file_id, kind, created_at
                     FROM team_artifacts WHERE team_id = ?1 ORDER BY created_at, id",
                )
                .map_err(|e| storage_err(e, "artifacts list prepare"))?;
            let rows = stmt
                .query_map([team_id], artifact_row_from)
                .map_err(|e| storage_err(e, "artifacts list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "artifacts list read"))?;
            Ok(rows)
        })
    }

    pub fn purge_for_team(db: &Db, team_id: &str) -> Result<usize, StorageError> {
        db.with_conn(|conn| {
            let a = conn
                .execute("DELETE FROM team_artifacts WHERE team_id = ?1", [team_id])
                .map_err(|e| storage_err(e, "artifacts purge"))?;
            let t = conn
                .execute("DELETE FROM team_tasks WHERE team_id = ?1", [team_id])
                .map_err(|e| storage_err(e, "tasks purge"))?;
            Ok(a + t)
        })
    }
}

/// Convenience for the API layer: rebuild the pure ledger facts from
/// persisted rows (status strings → TaskStatus).
fn status_of(s: &str) -> Result<TaskStatus, StorageError> {
    match s {
        "pending" => Ok(TaskStatus::Pending),
        "ready" => Ok(TaskStatus::Ready),
        "running" => Ok(TaskStatus::Running),
        "completed" => Ok(TaskStatus::Completed),
        "failed" => Ok(TaskStatus::Failed),
        other => Err(StorageError::Invariant(format!(
            "unknown team task status '{other}'"
        ))),
    }
}

pub fn facts_from_rows(
    rows: &[TeamTaskRow],
    spec: &TeamSpec,
) -> Result<Vec<TaskFacts>, StorageError> {
    rows.iter()
        .map(|r| {
            let t = spec
                .tasks
                .iter()
                .find(|t| t.id == r.task_id)
                .ok_or_else(|| {
                    StorageError::Invariant(format!("task '{}' missing from spec", r.task_id))
                })?;
            Ok(TaskFacts {
                id: t.id.clone(),
                agent: t.agent.clone(),
                status: status_of(&r.status)?,
                depends_on: t.depends_on.clone(),
                produces: t.produces.clone(),
                consumes: t.consumes.clone(),
            })
        })
        .collect()
}

/// One-stop helper the API uses: produce via the pure ledger, then
/// persist. Refusals surface as HandoffError, mapped by the caller.
pub fn produce_and_record(
    db: &Db,
    team_id: &str,
    ledger: &mut ArtifactLedger,
    facts_map: &std::collections::BTreeMap<String, TaskFacts>,
    task_id: &str,
    input: ProduceInput,
) -> Result<ProducedArtifact, HandoffError> {
    let facts = facts_map
        .get(task_id)
        .ok_or_else(|| HandoffError::NotDeclared {
            task: task_id.to_string(),
            artifact: input.artifact.clone(),
        })?;
    let rec = ledger.produce(facts, input)?;
    TeamArtifactStore::record_produce(db, &format!("tar-{}", uuid::Uuid::now_v7()), team_id, &rec)
        .map_err(|e| HandoffError::NotDeclared {
            task: task_id.to_string(),
            artifact: format!("storage: {e}"),
        })?;
    Ok(rec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn db() -> Db {
        Db::open_in_memory().expect("db")
    }

    fn spec() -> TeamSpec {
        serde_json::from_value(json!({
            "name": "acme-scout",
            "agents": [
                {"name": "scout", "role": "research", "provider": "lm_studio", "model": "qwen3-8b"},
                {"name": "writer", "role": "author", "provider": "lm_studio", "model": "qwen3-32b"}
            ],
            "tasks": [
                {"id": "scrape", "agent": "scout", "produces": ["raw-leads"]},
                {"id": "draft", "agent": "writer", "depends_on": ["scrape"], "consumes": ["raw-leads"]}
            ],
        }))
        .expect("spec")
    }

    #[test]
    fn list_returns_every_team_in_creation_order() {
        let db = db();
        assert!(TeamStore::list(&db).expect("list").is_empty());
        TeamStore::create(&db, "team-a", &spec()).expect("create");
        TeamStore::create(&db, "team-b", &spec()).expect("create");
        let rows = TeamStore::list(&db).expect("list");
        assert_eq!(rows.len(), 2, "list must return every team");
        assert_eq!(rows[0].id, "team-a");
        assert_eq!(rows[1].id, "team-b");
        assert_eq!(rows[1].name, "acme-scout");
        // list() and get() agree on the persisted payload.
        let fetched = TeamStore::get(&db, "team-b").expect("get").expect("row");
        assert_eq!(rows[1].spec_json, fetched.spec_json);
    }

    #[test]
    fn invalid_specs_never_persist_and_valid_ones_instantiate_in_waves() {
        let db = db();
        let bad: TeamSpec = serde_json::from_value(json!({
            "name": "loop",
            "agents": [{"name": "a", "provider": "p", "model": "m"}],
            "tasks": [
                {"id": "x", "agent": "a", "depends_on": ["y"]},
                {"id": "y", "agent": "a", "depends_on": ["x"]}
            ],
        }))
        .expect("spec");
        let err = TeamStore::create(&db, "team-bad", &bad).expect_err("refused");
        assert!(err.to_string().contains("invalid team spec"), "{err}");
        assert!(TeamStore::get(&db, "team-bad").expect("get").is_none());

        let row = TeamStore::create(&db, "team-1", &spec()).expect("create");
        assert_eq!(row.name, "acme-scout");
        let tasks = TeamTaskStore::instantiate(&db, "team-1", &spec()).expect("instantiate");
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].task_id, "scrape");
        assert_eq!(tasks[0].wave, 0);
        assert_eq!(tasks[1].task_id, "draft");
        assert_eq!(tasks[1].wave, 1);
        assert!(tasks.iter().all(|t| t.status == "pending"));
    }

    #[test]
    fn advance_flips_only_dependency_satisfied_tasks() {
        let db = db();
        TeamStore::create(&db, "team-2", &spec()).expect("create");
        let tasks = TeamTaskStore::instantiate(&db, "team-2", &spec()).expect("instantiate");
        let scrape = tasks
            .iter()
            .find(|t| t.task_id == "scrape")
            .expect("scrape");
        let draft = tasks.iter().find(|t| t.task_id == "draft").expect("draft");

        // Wave 0 has NO dependencies → ready immediately (vacuously
        // satisfied); draft still waits on scrape.
        let flipped = TeamTaskStore::advance(&db, "team-2").expect("advance");
        assert_eq!(flipped, vec!["scrape".to_string()], "{flipped:?}");

        // scrape starts and completes → draft flips to ready.
        assert!(TeamTaskStore::start(&db, &scrape.id).expect("start"));
        assert!(TeamTaskStore::complete(&db, &scrape.id).expect("complete"));
        let flipped = TeamTaskStore::advance(&db, "team-2").expect("advance");
        assert_eq!(flipped, vec!["draft".to_string()]);
        let rows = TeamTaskStore::list_for_team(&db, "team-2").expect("rows");
        assert_eq!(
            rows.iter()
                .find(|r| r.task_id == "draft")
                .expect("draft")
                .status,
            "ready"
        );

        // Failing a task marks it failed (terminal for the row).
        assert!(TeamTaskStore::fail(&db, &draft.id).expect("fail"));
        assert_eq!(
            TeamTaskStore::list_for_team(&db, "team-2")
                .expect("rows")
                .iter()
                .find(|r| r.task_id == "draft")
                .expect("draft")
                .status,
            "failed"
        );
    }

    #[test]
    fn produce_and_handoff_rows_carry_full_provenance() {
        let db = db();
        let spec = spec();
        TeamStore::create(&db, "team-3", &spec).expect("create");
        let tasks = TeamTaskStore::instantiate(&db, "team-3", &spec).expect("instantiate");
        let facts = facts_from_rows(&tasks, &spec).expect("facts");
        let facts_map: BTreeMap<String, TaskFacts> =
            facts.iter().map(|f| (f.id.clone(), f.clone())).collect();
        let mut ledger = ArtifactLedger::default();

        // Produce while running → persisted row.
        let scrape_facts = facts_map.get("scrape").expect("scrape facts").clone();
        let mut running = scrape_facts.clone();
        running.status = TaskStatus::Running;
        let mut facts_map_running = facts_map.clone();
        facts_map_running.insert("scrape".to_string(), running.clone());
        TeamTaskStore::start(
            &db,
            &tasks
                .iter()
                .find(|t| t.task_id == "scrape")
                .expect("row")
                .id,
        )
        .expect("start");
        // Rebuild facts from rows (status running now).
        let rows = TeamTaskStore::list_for_team(&db, "team-3").expect("rows");
        let facts = facts_from_rows(&rows, &spec).expect("facts");
        let facts_map: BTreeMap<String, TaskFacts> =
            facts.iter().map(|f| (f.id.clone(), f.clone())).collect();

        let rec = produce_and_record(
            &db,
            "team-3",
            &mut ledger,
            &facts_map,
            "scrape",
            ProduceInput {
                artifact: "raw-leads".to_string(),
                sha256: format!("{:0>64}", "ab"),
                workspace_file_id: Some("wsf-7".to_string()),
            },
        )
        .expect("produce");
        assert_eq!(rec.agent, "scout");

        // Consume before the producer completes → refusal (no row).
        let err = {
            let draft = facts_map.get("draft").expect("draft").clone();
            ledger
                .consume(&draft, &facts_map, "raw-leads")
                .expect_err("deps not done")
        };
        assert!(matches!(err, HandoffError::DependencyNotCompleted { .. }));

        // Complete the producer, then the handoff row lands.
        TeamTaskStore::complete(
            &db,
            &tasks
                .iter()
                .find(|t| t.task_id == "scrape")
                .expect("row")
                .id,
        )
        .expect("complete");
        let rows = TeamTaskStore::list_for_team(&db, "team-3").expect("rows");
        let facts = facts_from_rows(&rows, &spec).expect("facts");
        let facts_map: BTreeMap<String, TaskFacts> =
            facts.iter().map(|f| (f.id.clone(), f.clone())).collect();
        let draft_facts = facts_map.get("draft").expect("draft").clone();
        let handoff = ledger
            .consume(&draft_facts, &facts_map, "raw-leads")
            .expect("handoff");
        TeamArtifactStore::record_handoff(&db, "tar-h1", "team-3", &handoff).expect("row");

        let rows = TeamArtifactStore::list_for_team(&db, "team-3").expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, "produced");
        assert_eq!(rows[0].producer_agent, "scout");
        assert_eq!(rows[0].workspace_file_id.as_deref(), Some("wsf-7"));
        assert_eq!(rows[1].kind, "handoff");
        assert_eq!(rows[1].consumer_agent.as_deref(), Some("writer"));

        // Purge clears tasks + artifacts (2 artifact rows + 2 tasks).
        assert_eq!(
            TeamArtifactStore::purge_for_team(&db, "team-3").expect("purge"),
            4
        );
        assert!(TeamArtifactStore::list_for_team(&db, "team-3")
            .expect("rows")
            .is_empty());
        assert!(TeamTaskStore::list_for_team(&db, "team-3")
            .expect("rows")
            .is_empty());
    }
}
