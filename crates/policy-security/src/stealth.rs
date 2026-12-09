//! M7-07 (ADR-062): the Stealth Backend plugin interface.
//!
//! A coherent, HONEST fingerprint profile for browser sessions plus a
//! plugin adapter for user-supplied stealth binaries. The honesty rule
//! is absolute: stock Chromium is NEVER claimed to be a stealth fork.
//! `origin` always says what is really running, `capabilities` only
//! lists what the chosen backend really provides, and a configured
//! patched/external binary that is missing or not executable resolves
//! to NONE (the caller learns stealth is inactive — never a silent
//! fallback that would lie about what launched).

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What actually runs underneath the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StealthBackendKind {
    /// The vendored/managed stock Chromium build.
    StockChromium,
    /// A user-supplied patched Chromium build (private fork).
    PatchedChromium,
    /// A separately licensed external stealth binary.
    ExternalBinary,
}

impl StealthBackendKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "stock" => Some(Self::StockChromium),
            "patched" => Some(Self::PatchedChromium),
            "external" => Some(Self::ExternalBinary),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::StockChromium => "stock",
            Self::PatchedChromium => "patched",
            Self::ExternalBinary => "external",
        }
    }
}

/// One coherent fingerprint: every field agrees with every other
/// (viewport fits inside screen, locale pairs with the timezone, UA
/// matches the real binary version). No per-field randomness that would
/// contradict the rest of the surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintProfile {
    pub locale: String,
    pub timezone_id: String,
    pub viewport: (u32, u32),
    pub screen: (u32, u32),
    pub user_agent: Option<String>,
}

impl FingerprintProfile {
    /// The consistent default: en-US + UTC (a REAL pair — the browser
    /// and the Intl APIs agree), 1280x720 viewport inside a 1920x1080
    /// screen, and the UA left as the binary's own (stock Chromium
    /// reports its true version — overriding it would be a lie).
    #[must_use]
    pub fn consistent_default() -> Self {
        Self {
            locale: "en-US".to_string(),
            timezone_id: "UTC".to_string(),
            viewport: (1280, 720),
            screen: (1920, 1080),
            user_agent: None,
        }
    }

    /// Env-driven overrides (LBAP_STEALTH_LOCALE / _TIMEZONE / _VIEWPORT).
    /// A viewport that does not fit inside the screen is REFUSED — an
    /// incoherent profile is worse than the default.
    #[must_use]
    pub fn from_env() -> Self {
        let mut profile = Self::consistent_default();
        if let Ok(locale) = std::env::var("LBAP_STEALTH_LOCALE") {
            if !locale.trim().is_empty() {
                profile.locale = locale.trim().to_string();
            }
        }
        if let Ok(tz) = std::env::var("LBAP_STEALTH_TIMEZONE") {
            if !tz.trim().is_empty() {
                profile.timezone_id = tz.trim().to_string();
            }
        }
        if let Ok(vp) = std::env::var("LBAP_STEALTH_VIEWPORT") {
            if let Some((w, h)) = parse_dimensions(&vp) {
                if w <= profile.screen.0 && h <= profile.screen.1 {
                    profile.viewport = (w, h);
                }
            }
        }
        if let Ok(screen) = std::env::var("LBAP_STEALTH_SCREEN") {
            if let Some((w, h)) = parse_dimensions(&screen) {
                profile.screen = (w, h);
                // Re-check coherence after the screen change.
                if profile.viewport.0 > w || profile.viewport.1 > h {
                    profile.viewport = (w.min(1280), h.min(720));
                }
            }
        }
        profile
    }
}

/// Parse "1280x720" (lowercase x) into dimensions.
fn parse_dimensions(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.trim().split_once('x')?;
    let w = w.trim().parse().ok()?;
    let h = h.trim().parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

/// The resolved stealth backend: what to launch, with which real flags
/// and env, and how to describe it honestly.
#[derive(Debug, Clone)]
pub struct StealthBackend {
    pub kind: StealthBackendKind,
    /// The user-supplied binary (patched/external only).
    pub binary_path: Option<PathBuf>,
    pub fingerprint: FingerprintProfile,
}

impl StealthBackend {
    /// The testable core: explicit kind + binary (None = read env).
    /// Returns (backend, honest-note). See `from_env` for the contract.
    #[must_use]
    pub fn from_env_checked(
        kind_raw: &str,
        binary: Option<&str>,
    ) -> Option<(Self, Option<String>)> {
        let kind = if kind_raw.trim().is_empty() {
            StealthBackendKind::StockChromium
        } else {
            match StealthBackendKind::parse(kind_raw.trim()) {
                Some(k) => k,
                None => {
                    return Some((
                        Self {
                            kind: StealthBackendKind::StockChromium,
                            binary_path: None,
                            fingerprint: FingerprintProfile::from_env(),
                        },
                        Some(format!(
                            "unknown LBAP_STEALTH_BACKEND {kind_raw:?} — running stock with the consistent profile"
                        )),
                    ));
                }
            }
        };
        let fingerprint = FingerprintProfile::from_env();
        if kind == StealthBackendKind::StockChromium {
            return Some((
                Self {
                    kind,
                    binary_path: None,
                    fingerprint,
                },
                None,
            ));
        }
        let Some(binary) = binary.filter(|b| !b.trim().is_empty()) else {
            return Some((
                Self {
                    kind: StealthBackendKind::StockChromium,
                    binary_path: None,
                    fingerprint,
                },
                Some(format!(
                    "LBAP_STEALTH_BACKEND={} requires LBAP_STEALTH_BINARY — stealth INACTIVE, running stock",
                    kind.as_str()
                )),
            ));
        };
        let path = PathBuf::from(binary.trim());
        if !is_executable(&path) {
            return Some((
                Self {
                    kind: StealthBackendKind::StockChromium,
                    binary_path: None,
                    fingerprint,
                },
                Some(format!(
                    "stealth binary {} is missing or not executable — stealth INACTIVE, running stock",
                    path.display()
                )),
            ));
        }
        Some((
            Self {
                kind,
                binary_path: Some(path),
                fingerprint,
            },
            None,
        ))
    }

    /// Resolve from the environment. Honest contract:
    /// - unset or `stock` → the managed Chromium with the consistent
    ///   profile (origin says exactly that);
    /// - `patched`/`external` → LBAP_STEALTH_BINARY must exist and be
    ///   executable, otherwise this returns None (stealth INACTIVE;
    ///   the caller reports the reason — never a silent stock fallback
    ///   dressed up as the plugin).
    #[must_use]
    pub fn from_env() -> Option<(Self, Option<String>)> {
        let kind_raw = std::env::var("LBAP_STEALTH_BACKEND").unwrap_or_default();
        let binary = std::env::var("LBAP_STEALTH_BINARY")
            .ok()
            .map(|b| b.to_string());
        Self::from_env_checked(&kind_raw, binary.as_deref())
    }

    /// Real launch flags for the resolved backend. Stock Chromium gets
    /// locale consistency only (`--lang`); it NEVER gets a spoofed UA
    /// (the true version string is the honest one). Patched/external
    /// binaries may receive the profile UA if one is configured.
    #[must_use]
    pub fn launch_args(&self) -> Vec<String> {
        let mut args = vec![format!("--lang={}", self.fingerprint.locale)];
        if self.kind != StealthBackendKind::StockChromium {
            if let Some(ua) = &self.fingerprint.user_agent {
                args.push(format!("--user-agent={ua}"));
            }
        }
        args
    }

    /// Real child-process env: the timezone (the OS clock APIs read it)
    /// and the locale (glibc reads LANG for collation/formatting).
    #[must_use]
    pub fn env_vars(&self) -> Vec<(String, String)> {
        vec![
            ("TZ".to_string(), self.fingerprint.timezone_id.clone()),
            (
                "LANG".to_string(),
                format!("{}.UTF-8", self.fingerprint.locale),
            ),
        ]
    }

    /// HONEST capabilities per backend kind. Stock Chromium is a real
    /// browser with a coherent profile — it is NOT a stealth fork and
    /// the list says so.
    #[must_use]
    pub fn capabilities(&self) -> Vec<String> {
        match self.kind {
            StealthBackendKind::StockChromium => vec![
                "consistent-locale-timezone-viewport-screen".to_string(),
                "true-user-agent".to_string(),
                "no-stealth-patches".to_string(),
            ],
            StealthBackendKind::PatchedChromium => vec![
                "consistent-locale-timezone-viewport-screen".to_string(),
                "user-supplied-patched-binary".to_string(),
                "capabilities-unverified-by-lbap".to_string(),
            ],
            StealthBackendKind::ExternalBinary => vec![
                "consistent-locale-timezone-viewport-screen".to_string(),
                "external-licensed-binary".to_string(),
                "capabilities-unverified-by-lbap".to_string(),
            ],
        }
    }

    /// The honest descriptor for the status surface.
    #[must_use]
    pub fn describe(&self, note: Option<&str>) -> Value {
        let origin = match self.kind {
            StealthBackendKind::StockChromium => "stock-chromium".to_string(),
            StealthBackendKind::PatchedChromium => "user-patched-chromium".to_string(),
            StealthBackendKind::ExternalBinary => "external-licensed-binary".to_string(),
        };
        json!({
            "kind": self.kind.as_str(),
            "origin": origin,
            "binaryPath": self.binary_path.as_ref().map(|p| p.display().to_string()),
            "fingerprint": {
                "locale": self.fingerprint.locale,
                "timezoneId": self.fingerprint.timezone_id,
                "viewport": self.fingerprint.viewport,
                "screen": self.fingerprint.screen,
                "userAgentOverride": self.fingerprint.user_agent,
            },
            "capabilities": self.capabilities(),
            "honestNote": "stock Chromium is a coherent-profile browser, not a stealth fork",
            "note": note,
        })
    }
}

/// Executable check without the unix-only PermissionsExt in tests.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_is_coherent() {
        let p = FingerprintProfile::consistent_default();
        assert!(p.viewport.0 <= p.screen.0 && p.viewport.1 <= p.screen.1);
        assert_eq!(p.locale, "en-US");
        assert_eq!(p.timezone_id, "UTC");
        assert!(p.user_agent.is_none(), "stock reports its TRUE version");
    }

    #[test]
    fn stock_backend_never_claims_stealth() {
        let (backend, note) = StealthBackend::from_env_checked("stock", None).expect("stock");
        let caps = backend.capabilities();
        assert!(caps.contains(&"no-stealth-patches".to_string()));
        let described = backend.describe(note.as_deref());
        assert_eq!(described["origin"], "stock-chromium");
        assert!(described["honestNote"]
            .as_str()
            .unwrap()
            .contains("not a stealth fork"));
        assert!(backend.binary_path.is_none());
    }

    #[test]
    fn patched_without_binary_is_honestly_inactive() {
        let (backend, note) = StealthBackend::from_env_checked("patched", None).expect("resolve");
        assert_eq!(backend.kind, StealthBackendKind::StockChromium);
        assert!(note.unwrap().contains("INACTIVE"));
    }

    #[test]
    fn patched_with_executable_binary_is_active() {
        // /bin/true exists and is executable everywhere.
        let (backend, note) =
            StealthBackend::from_env_checked("patched", Some("/bin/true")).expect("resolve");
        assert_eq!(backend.kind, StealthBackendKind::PatchedChromium);
        assert_eq!(
            backend.binary_path.as_ref().unwrap().display().to_string(),
            "/bin/true"
        );
        assert!(note.is_none());
        let caps = backend.capabilities();
        assert!(caps.contains(&"user-supplied-patched-binary".to_string()));
    }

    #[test]
    fn missing_binary_falls_back_to_stock_with_a_reason() {
        let (backend, note) =
            StealthBackend::from_env_checked("external", Some("/nonexistent/stealth-bin"))
                .expect("resolve");
        assert_eq!(backend.kind, StealthBackendKind::StockChromium);
        assert!(note.unwrap().contains("missing or not executable"));
    }

    #[test]
    fn launch_args_and_env_are_real() {
        let (backend, _) = StealthBackend::from_env_checked("stock", None).expect("stock");
        let args = backend.launch_args();
        assert!(args.contains(&"--lang=en-US".to_string()));
        assert!(
            !args.iter().any(|a| a.starts_with("--user-agent=")),
            "stock never spoofs UA"
        );
        let env = backend.env_vars();
        assert!(env.contains(&("TZ".to_string(), "UTC".to_string())));
        assert!(env.contains(&("LANG".to_string(), "en-US.UTF-8".to_string())));
    }

    #[test]
    fn dimensions_parse_and_refuse_incoherent_viewports() {
        assert_eq!(parse_dimensions("1280x720"), Some((1280, 720)));
        assert_eq!(parse_dimensions("abc"), None);
        assert_eq!(parse_dimensions("0x720"), None);
        // A 2560-wide viewport inside the default 1920 screen must NOT be
        // adopted (coherence beats the override).
        std::env::set_var("LBAP_STEALTH_VIEWPORT", "2560x1440");
        let p = FingerprintProfile::from_env();
        assert!(
            p.viewport.0 <= p.screen.0,
            "viewport stays inside the screen"
        );
        std::env::remove_var("LBAP_STEALTH_VIEWPORT");
    }
}
