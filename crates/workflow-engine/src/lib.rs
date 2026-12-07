//! LBAP v5.0 deterministic workflow engine (PSD §3.5 / M3-05, ADR-038).
//!
//! Three properties, all enforced here and nowhere else:
//!
//! 1. **Deterministic, no-LLM execution.** A workflow is a versioned
//!    list of steps (kind + payload). Executing one never consults an
//!    LLM — the engine only VALIDATES steps, computes the same
//!    action digests as the approval engine (M3-04), and advances a
//!    cursor. The browser runs later; the plan is fixed first.
//! 2. **The approval gate is mechanical.** A step whose policy
//!    decision is `RequiresApproval` STOPS the execution with status
//!    `AwaitingApproval` and the exact digest a human must grant. A
//!    step whose digest has no granted approval cannot pass the gate —
//!    this is the enforcement point promised in ADR-037.
//! 3. **Versions are immutable; repair is gated.** A new version is an
//!    INSERT, never an UPDATE. AI-assisted repair submits a candidate
//!    definition that must pass a deterministic test gate (schema
//!    validation + a digest diff against the base version) before it
//!    can become version n+1; a failing candidate produces errors, not
//!    a version.

pub mod cron;
pub mod engine;
pub mod execute;
pub mod repair;

pub use cron::{next_fire_times, parse_cron, CronError, OverlapPolicy, ScheduleSpec};
pub use engine::{ExecutionState, ExecutionStatus, StepOutcome, WorkflowExecutor};
pub use engine::{StepDef, WorkflowDef, WorkflowError};
pub use execute::{StepRunner, UnavailableRunner};
pub use repair::{repair_gate, RepairGateReport};
