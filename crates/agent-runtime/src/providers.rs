//! Local LLM provider registry (PSD §3.2): the verified endpoint map for
//! local-first inference servers. Lifecycle/admin routes are strictly
//! separated from inference routes so the Split-Plane Egress Proxy can
//! bridge inference only (ADR: split-plane security).

use std::collections::BTreeMap;

/// Supported provider kinds, in LBAP's local-first priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    LmStudio,
    UnslothStudio,
    Ollama,
    LlamaCpp,
    Vllm,
    Sglang,
    OpenAiCompatible,
}

impl ProviderKind {
    /// Parse the canonical wire name (round-trips with `as_str`).
    #[must_use]
    pub fn parse(wire: &str) -> Option<Self> {
        Self::all_kinds()
            .iter()
            .copied()
            .find(|k| k.as_str() == wire)
    }

    /// Every kind, for exhaustive iteration (registry/config UIs).
    #[must_use]
    pub fn all_kinds() -> &'static [ProviderKind] {
        &[
            Self::LmStudio,
            Self::UnslothStudio,
            Self::Ollama,
            Self::LlamaCpp,
            Self::Vllm,
            Self::Sglang,
            Self::OpenAiCompatible,
        ]
    }

    /// Canonical wire name (used in configs, DB rows, and the API).
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::LmStudio => "lm_studio",
            Self::UnslothStudio => "unsloth_studio",
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llama_cpp",
            Self::Vllm => "vllm",
            Self::Sglang => "sglang",
            Self::OpenAiCompatible => "openai_compatible",
        }
    }

    /// Inference route (OpenAI-compatible chat tool calling). LM Studio
    /// exposes `/v1/chat/completions` — NEVER the admin-plane `/api/v1/chat`.
    #[must_use]
    pub const fn inference_path(&self) -> &'static str {
        match self {
            Self::UnslothStudio => "/v1/messages",
            Self::Ollama
            | Self::LlamaCpp
            | Self::Vllm
            | Self::Sglang
            | Self::LmStudio
            | Self::OpenAiCompatible => "/v1/chat/completions",
        }
    }

    /// Model/context discovery route used to auto-clamp `max_context_chars`.
    #[must_use]
    pub const fn discovery_path(&self) -> &'static str {
        match self {
            Self::LmStudio => "/api/v1/models",
            Self::Ollama => "/api/tags",
            Self::UnslothStudio => "/v1/models",
            Self::LlamaCpp | Self::Vllm | Self::Sglang | Self::OpenAiCompatible => "/v1/models",
        }
    }
}

/// Verified default ports (documented upstream defaults; every value stays
/// user-configurable).
pub fn default_ports() -> BTreeMap<&'static str, u16> {
    BTreeMap::from([
        ("lm_studio", 1234),
        ("unsloth_studio", 8000),
        ("ollama", 11_434),
        ("llama_cpp", 8080),
        ("vllm", 8000),
        ("sglang", 30_000),
        ("openai_compatible", 8000),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_and_routes_are_stable() {
        assert_eq!(ProviderKind::LmStudio.as_str(), "lm_studio");
        assert_eq!(
            ProviderKind::LmStudio.inference_path(),
            "/v1/chat/completions"
        );
        assert_eq!(ProviderKind::LmStudio.discovery_path(), "/api/v1/models");
        assert_eq!(ProviderKind::Ollama.discovery_path(), "/api/tags");
        assert_eq!(ProviderKind::UnslothStudio.inference_path(), "/v1/messages");
    }

    #[test]
    fn lm_studio_admin_plane_never_doubles_as_inference() {
        // Regression guard: the spec-forbidden route must not appear.
        assert_ne!(ProviderKind::LmStudio.inference_path(), "/api/v1/chat");
    }

    #[test]
    fn wire_names_round_trip_through_parse() {
        for kind in ProviderKind::all_kinds() {
            assert_eq!(ProviderKind::parse(kind.as_str()), Some(*kind));
        }
        assert_eq!(ProviderKind::parse("not_a_provider"), None);
        assert_eq!(ProviderKind::parse(""), None);
    }

    #[test]
    fn default_ports_cover_every_provider() {
        let ports = default_ports();
        for kind in [
            ProviderKind::LmStudio,
            ProviderKind::UnslothStudio,
            ProviderKind::Ollama,
            ProviderKind::LlamaCpp,
            ProviderKind::Vllm,
            ProviderKind::Sglang,
            ProviderKind::OpenAiCompatible,
        ] {
            assert!(
                ports.contains_key(kind.as_str()),
                "missing {}",
                kind.as_str()
            );
        }
        assert_eq!(ports["lm_studio"], 1234);
        assert_eq!(ports["ollama"], 11_434);
        assert_eq!(ports["unsloth_studio"], 8000);
    }
}
