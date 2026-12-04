//! LBAP v5.0 storage engine: SQLite (WAL) via `rusqlite`, embedded
//! migrations, durable transactional event log, and ZDR secure purge.
//! PostgreSQL/S3 adapters land in M4 behind the same traits (ADR-008/ADR-011).

pub mod engine;
pub mod events;
pub mod migrations;

pub use engine::{Db, StorageError};
pub use events::EventStore;
pub use migrations::MIGRATIONS;
