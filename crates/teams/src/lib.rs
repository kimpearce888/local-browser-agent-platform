//! LBAP v5.0 multi-agent team orchestration (PSD §3.6 / M3-06, ADR-039).
//!
//! Four properties, all enforced in this crate and nowhere else:
//!
//! 1. **The DAG is verified before anything runs.** A team is named
//!    agents + named tasks + explicit dependencies. Validation
//!    rejects: duplicate agent names, duplicate task ids, tasks that
//!    reference unknown agents or tasks, self-dependencies, cycles
//!    (Kahn), tasks that consume artifacts nobody produces, two
//!    producers for one artifact, and consumers whose producer is not
//!    inside their transitive dependency closure. The full error list
//!    comes back, not the first failure.
//! 2. **Waves are the concurrency structure.** `execution_waves`
//!    topologically levels the DAG; every task in a wave may run
//!    concurrently, which is exactly what the GPU/VRAM slot scheduler
//!    (M1-07) admits per agent-model candidate.
//! 3. **Agents are named and get unique browsers.** A team plan binds
//!    each agent to exactly one browser slot index (0..n); two agents
//!    never share a browser binding — the isolation M3-08's
//!    concurrent-4-agent test relies on.
//! 4. **Artifact handoff is a ledger, not a hope.** Produce/consume
//!    records form a pure state machine: consume requires the
//!    artifact already produced and all of the consumer's direct
//!    dependencies completed; every handoff records producer agent →
//!    consumer agent with the content hash.
//!
//! No LLM is consulted anywhere in planning: the team graph, waves,
//! slot plan and handoff rules are pure functions of the spec.

pub mod handoff;
pub mod runner;
pub mod slots;
pub mod spec;

pub use handoff::{ArtifactLedger, HandoffError, HandoffRecord, ProduceInput};
pub use runner::{RunOutcome, TaskRunner, TaskRunnerReport, UnavailableTaskRunner};
pub use slots::{AgentBinding, TeamSlotPlan};
pub use spec::{execution_waves, validate, AgentSpec, DagError, TaskSpec, TeamSpec};
