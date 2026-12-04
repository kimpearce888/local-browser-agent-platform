//! Strongly-typed identifiers.
//!
//! LBAP uses UUIDv7 (time-ordered, per PSD §2 "ULID/UUIDv7 IDs") so that
//! entities sort by creation time without a separate monotonic counter.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::DomainError;

/// Identifier for every LBAP entity (runs, sessions, browsers, profiles…).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LbapId(Uuid);

impl LbapId {
    /// Generate a fresh UUIDv7 identifier.
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::now_v7())
    }

    /// Parse from a canonical hyphenated string.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        Uuid::parse_str(s)
            .map(Self)
            .map_err(|e| DomainError::Validation(format!("invalid LbapId '{s}': {e}")))
    }

    #[must_use]
    pub const fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl fmt::Display for LbapId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_version7_and_time_ordered() {
        let a = LbapId::generate();
        let b = LbapId::generate();
        assert_eq!(a.as_uuid().get_version_num(), 7);
        assert_eq!(b.as_uuid().get_version_num(), 7);
        assert!(a < b, "UUIDv7 must be monotonic: {a} !< {b}");
    }

    #[test]
    fn parse_roundtrip_and_rejects_garbage() {
        let id = LbapId::generate();
        let parsed = LbapId::parse(&id.to_string()).expect("canonical string parses");
        assert_eq!(parsed, id);
        assert!(LbapId::parse("not-a-uuid").is_err());
        assert!(LbapId::parse("").is_err());
    }

    #[test]
    fn serde_roundtrip_is_transparent() {
        let id = LbapId::generate();
        let json = serde_json::to_string(&id).expect("serialize");
        assert_eq!(json, format!("\"{id}\""));
        let back: LbapId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, id);
    }
}
