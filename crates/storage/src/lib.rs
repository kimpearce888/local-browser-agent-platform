//! LBAP v5.0 storage engine: SQLite (WAL) via `rusqlite`, embedded
//! migrations, durable transactional event log, idempotent run rows, the
//! atomic XDG artifact/workspace store, and ZDR secure purge.
//! PostgreSQL/S3 adapters land in M4 behind the same traits (ADR-008/ADR-011).

pub mod approvals;
pub mod artifacts;
pub mod engine;
pub mod events;
pub mod iam;
pub mod integrations;
pub mod migrations;
pub mod profiles;
pub mod proxies;
pub mod queue;
pub mod redaction;
pub mod registries;
pub mod webhooks;
pub use approvals::{ApprovalRow, ApprovalStore, ConsumeOutcome, NewApproval};
pub use challenge::{ChallengeRow, ChallengeStore};
pub use integrations::{IntegrationRow, IntegrationStore};
pub use proxies::{ProxyProviderRow, ProxyProviderStore};
pub use queue::{QueueStore, SessionMessageRow, CLAIM_PRIORITY};
pub use registries::{
    ExtensionRow, ExtensionStore, FeedbackRow, FeedbackStore, NetworkPolicyRow, NetworkPolicyStore,
};
pub use schedules::ScheduleRow;
pub use schedules::ScheduleStore;
pub use sessions::{SessionPatch, SessionRow, SessionStore};
pub use share::{ShareRow, ShareStore};
pub use teams::{
    facts_from_rows, produce_and_record, TeamArtifactRow, TeamArtifactStore, TeamRow, TeamStore,
    TeamTaskRow, TeamTaskStore,
};
pub use webhooks::{WebhookDeliveryRow, WebhookRow, WebhookStore};
pub use workflows::{WorkflowExecutionRow, WorkflowExecutionStore, WorkflowRow, WorkflowStore};
pub use workspaces::{WorkspaceFileRow, WorkspaceRow, WorkspaceSize, WorkspaceStore};
pub use zdr::{disclosures as zdr_disclosures, maintenance as zdr_maintenance, ZdrReport};
pub mod challenge;
pub mod runs;
pub mod schedules;
pub mod sessions;
pub mod share;
pub mod teams;
pub mod workflows;
pub mod workspaces;
pub mod zdr;

pub use artifacts::{default_store_root, ArtifactError, ArtifactStore};
pub use engine::{Db, StorageError};
pub use events::EventStore;
pub use iam::{
    can, generate_api_token, hash_password, require_scope, token_hash, token_scopes_allows,
    validate_scope, verify_password, ApiTokenRow, AuditRow, IamError, IamSnapshot, IamStore,
    MembershipRow, Permission, RestoreReport, TeamRow as IamTeamRow, UsageRow, UserRow,
    GENESIS_HASH, ROLE_ADMIN, ROLE_MEMBER, ROLE_OWNER, ROLE_VIEWER, USER_ACTIVE, USER_DISABLED,
};
pub use migrations::MIGRATIONS;
pub use profiles::{ChromeKind, ProfileRow, ProfileSessionRow, ProfileStore, LOCAL_CHROME_WARNING};
pub use runs::{Created, RunRow, RunStore};
