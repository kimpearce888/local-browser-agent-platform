//! HAR 1.2 Network Collector (PSD §3.3 fan-out #3, ADR-056).
//!
//! Consumes the CDP events the multiplexer already broadcasts
//! (`Network.requestWillBeSent` / `responseReceived` /
//! `loadingFailed`) and maintains HAR 1.2 entries. REDACTION HAPPENS
//! BEFORE SERIALIZATION: the four credential header classes PSD
//! names (`Authorization`, `Cookie`, `Set-Cookie`,
//! `Proxy-Authorization`) lose their values in BOTH directions, the
//! structured cookie arrays export empty, and every surviving
//! string (header values, URL, query-string values) routes through
//! `storage::redaction::scrub` — the same canary engine as the
//! run-event write path (the ADR-0036 §7 mandate).

use crate::cdp::message::CdpEvent;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

/// Credential header classes redacted in BOTH request and response
/// headers, matched case-insensitively. Values become `[REDACTED]`
/// while the NAME survives: diagnostics keep the fact a credential
/// header was sent, never the credential.
pub const REDACTED_HEADER_NAMES: &[&str] = &[
    "authorization",
    "cookie",
    "set-cookie",
    "proxy-authorization",
];

/// Marker left in place of a redacted credential value.
pub const REDACTED_VALUE: &str = "[REDACTED]";

/// One request/response exchange, keyed by CDP `requestId`.
#[derive(Debug, Clone)]
struct HarEntry {
    request_id: String,
    started_date_time: String,
    method: String,
    url: String,
    request_headers: Vec<(String, String)>,
    status: i64,
    status_text: String,
    response_headers: Vec<(String, String)>,
    mime_type: String,
    wait_ms: f64,
    /// CDP monotonic timestamp of the request event (seconds); the
    /// response's wait time is the diff against THIS, because CDP
    /// carries `timestamp` on the event envelope, not in `response`.
    request_ts: f64,
    failed_error: Option<String>,
}

/// A HAR 1.2 Network Collector. Cheap to own; feed it every `CdpEvent`
/// the gateway broadcasts (non-Network methods are ignored).
#[derive(Debug, Default)]
pub struct HarCollector {
    entries: Vec<HarEntry>,
}

impl HarCollector {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one broadcast event. Unknown methods are ignored, so the
    /// collector can sit on the raw event stream unfiltered.
    pub fn observe(&mut self, event: &CdpEvent) {
        match event.method.as_str() {
            "Network.requestWillBeSent" => self.on_request(event),
            "Network.responseReceived" => self.on_response(event),
            "Network.loadingFailed" => self.on_failed(event),
            _ => {}
        }
    }

    fn on_request(&mut self, event: &CdpEvent) {
        let request = &event.params["request"];
        let url = request["url"].as_str().unwrap_or_default().to_string();
        let url = redacted_url(&url);
        // wallTime is seconds since the epoch (Chromium supplies it);
        // fall back to the receive moment being unknown rather than
        // inventing one.
        let started = match event.params["wallTime"].as_f64() {
            Some(secs) => wall_time_to_rfc3339(secs),
            None => String::new(),
        };
        self.entries.push(HarEntry {
            request_id: event.params["requestId"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            started_date_time: started,
            method: request["method"].as_str().unwrap_or("GET").to_string(),
            url,
            request_headers: redacted_headers(&request["headers"]),
            status: 0,
            status_text: String::new(),
            response_headers: Vec::new(),
            mime_type: String::new(),
            wait_ms: -1.0,
            request_ts: event.params["timestamp"].as_f64().unwrap_or(-1.0),
            failed_error: None,
        });
    }

    fn on_response(&mut self, event: &CdpEvent) {
        let response = &event.params["response"];
        let request_id = event.params["requestId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.request_id == request_id)
        {
            entry.status = response["status"].as_i64().unwrap_or(0);
            entry.status_text = response["statusText"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            entry.response_headers = redacted_headers(&response["headers"]);
            entry.mime_type = response["mimeType"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            // CDP timestamps are monotonically increasing seconds on
            // the EVENT envelope; wait = response ts - request ts, ms.
            if let Some(resp_ts) = event.params["timestamp"].as_f64() {
                if entry.request_ts >= 0.0 && resp_ts >= entry.request_ts {
                    entry.wait_ms = (resp_ts - entry.request_ts) * 1000.0;
                }
            }
        }
    }

    fn on_failed(&mut self, event: &CdpEvent) {
        let request_id = event.params["requestId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let error_text = event.params["errorText"]
            .as_str()
            .unwrap_or("failed")
            .to_string();
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.request_id == request_id)
        {
            entry.failed_error = Some(error_text);
            if entry.status == 0 {
                entry.status_text = entry
                    .failed_error
                    .clone()
                    .unwrap_or_else(|| "failed".to_string());
            }
        } else {
            // An unmatched failure is STILL forensics: export a
            // standalone failed entry (unknown request fields stay
            // honest-empty, never invented) instead of dropping it.
            self.entries.push(HarEntry {
                request_id,
                started_date_time: String::new(),
                method: String::new(),
                url: String::new(),
                request_headers: Vec::new(),
                status: 0,
                status_text: error_text.clone(),
                response_headers: Vec::new(),
                mime_type: String::new(),
                wait_ms: -1.0,
                request_ts: -1.0,
                failed_error: Some(error_text),
            });
        }
    }

    /// Number of entries collected (test/diagnostic seam).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The full HAR 1.2 envelope. Entries export in collection order;
    /// headers are HAR `[{name, value}]` arrays with credentials
    /// already redacted (see [`REDACTED_HEADER_NAMES`]).
    #[must_use]
    pub fn to_har_value(&self) -> Value {
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|e| {
                let query = parse_query_values(&e.url);
                let failed = e.failed_error.is_some() || e.status == 0;
                json!({
                    "startedDateTime": e.started_date_time,
                    "time": e.wait_ms.max(0.0),
                    "request": {
                        "method": e.method,
                        "url": e.url,
                        "httpVersion": "HTTP/1.1",
                        "headers": header_array(&e.request_headers),
                        "queryString": query,
                        "cookies": [],
                        "headersSize": -1,
                        "bodySize": 0,
                    },
                    "response": {
                        "status": e.status,
                        "statusText": if e.status_text.is_empty() && failed {
                            "failed".to_string()
                        } else {
                            e.status_text.clone()
                        },
                        "httpVersion": "HTTP/1.1",
                        "headers": header_array(&e.response_headers),
                        "cookies": [],
                        "content": {
                            "size": -1,
                            "mimeType": e.mime_type,
                        },
                        "redirectURL": "",
                        "headersSize": -1,
                        "bodySize": -1,
                    },
                    "cache": {},
                    "timings": {
                        "send": 0.0,
                        "wait": e.wait_ms,
                        "receive": 0.0,
                    },
                    "_error": e.failed_error.clone().unwrap_or_default(),
                })
            })
            .collect();
        json!({
            "log": {
                "version": "1.2",
                "creator": {
                    "name": "lbap-browser-runtime",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "entries": entries,
            }
        })
    }

    /// Persist atomically: write a tmp sibling then rename over the
    /// target, so a concurrent reader never sees a partial HAR.
    ///
    /// # Errors
    /// Underlying io errors from tmp write or rename.
    pub fn write_to(&self, path: &Path) -> std::io::Result<()> {
        let body = serde_json::to_string_pretty(&self.to_har_value())
            .expect("HAR value is always serializable");
        let tmp = path.with_extension("har.tmp");
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)
    }
}

/// Redact a header JSON object into ordered (name, value) pairs with
/// the credential classes stripped, surviving values scrubbed.
fn redacted_headers(headers: &Value) -> Vec<(String, String)> {
    let Some(map) = headers.as_object() else {
        return Vec::new();
    };
    map.iter()
        .map(|(name, value)| {
            let value = value.as_str().unwrap_or_default().to_string();
            if REDACTED_HEADER_NAMES.contains(&name.to_lowercase().as_str()) {
                (name.clone(), REDACTED_VALUE.to_string())
            } else {
                let (scrubbed, _) = storage::redaction::scrub(&value);
                (name.clone(), scrubbed)
            }
        })
        .collect()
}

/// Scrub the URL (query strings carry credentials all the time).
fn redacted_url(url: &str) -> String {
    let (scrubbed, _) = storage::redaction::scrub(url);
    scrubbed
}

/// Parse `?a=1&b=2` into HAR queryString pairs, scrubbing each value.
fn parse_query_values(url: &str) -> Vec<Value> {
    let Some(idx) = url.find('?') else {
        return Vec::new();
    };
    url[idx + 1..]
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = match pair.split_once('=') {
                Some((n, v)) => (n, v),
                None => (pair, ""),
            };
            let (scrubbed, _) = storage::redaction::scrub(value);
            json!({"name": name, "value": scrubbed})
        })
        .collect()
}

/// HAR header array; values are ALREADY redacted by the caller.
fn header_array(headers: &[(String, String)]) -> Vec<Value> {
    headers
        .iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect()
}

/// Seconds-since-epoch -> RFC 3339 UTC. Implemented with jiff-free
/// integer math (no new dependency): good to the second until 2262.
fn wall_time_to_rfc3339(secs: f64) -> String {
    let total = secs.floor() as i64;
    let days = total.div_euclid(86_400);
    let rem = total.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mth <= 2 { y + 1 } else { y };
    format!("{year:04}-{mth:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A realistic `Network.requestWillBeSent` event.
    fn request_event(url: &str, ts: f64, wall: f64, headers: Value) -> CdpEvent {
        CdpEvent {
            method: "Network.requestWillBeSent".to_string(),
            params: json!({
                "requestId": "R-1",
                "timestamp": ts,
                "wallTime": wall,
                "request": {"url": url, "method": "GET", "headers": headers},
            }),
            session_id: Some("S-1".to_string()),
        }
    }

    fn response_event(status: u16, ts: f64, headers: Value) -> CdpEvent {
        CdpEvent {
            method: "Network.responseReceived".to_string(),
            params: json!({
                "requestId": "R-1",
                "timestamp": ts,
                "response": {
                    "status": status,
                    "statusText": "OK",
                    "mimeType": "application/json",
                    "headers": headers,
                },
            }),
            session_id: Some("S-1".to_string()),
        }
    }

    #[test]
    fn credential_headers_lose_values_both_directions() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://api.example/v1/x",
            10.0,
            1_700_000_000.0,
            json!({"Authorization": "Bearer sk-live-abc", "Cookie": "sid=xyz; a=b", "X-Custom": "keep"}),
        ));
        c.observe(&response_event(
            200,
            10.25,
            json!({
                "Set-Cookie": "sess=SECRET; HttpOnly",
                "Proxy-Authorization": "Basic pw",
                "X-Keep": "fine",
            }),
        ));
        let doc = c.to_har_value();
        let entry = &doc["log"]["entries"][0];
        let req_headers = &entry["request"]["headers"];
        assert_eq!(req_headers[0]["name"], "Authorization");
        assert_eq!(req_headers[0]["value"], REDACTED_VALUE, "{req_headers}");
        assert_eq!(req_headers[1]["value"], REDACTED_VALUE);
        assert_eq!(req_headers[2]["name"], "X-Custom");
        assert_eq!(req_headers[2]["value"], "keep");
        let resp_headers = &entry["response"]["headers"];
        assert_eq!(resp_headers[0]["value"], REDACTED_VALUE, "{resp_headers}");
        assert_eq!(resp_headers[1]["value"], REDACTED_VALUE);
        assert_eq!(resp_headers[2]["value"], "fine");
        // No credential value survives anywhere in the document.
        let rendered = doc.to_string();
        assert!(!rendered.contains("sk-live-abc"));
        assert!(!rendered.contains("sid=xyz"));
        assert!(!rendered.contains("sess=SECRET"));
        assert!(!rendered.contains("Basic pw"));
    }

    #[test]
    fn canaries_are_scrubbed_from_url_headers_and_query() {
        // Unique needle: other tests may have installed a redactor
        // already (process-global, module-parallel).
        let canary = format!("lbap-har-canary-{}", std::process::id());
        let redactor = std::sync::Arc::new(
            storage::redaction::CanaryRedactor::new(std::slice::from_ref(&canary))
                .expect("redactor"),
        );
        storage::redaction::install(std::sync::Arc::clone(&redactor));

        let mut c = HarCollector::new();
        c.observe(&request_event(
            &format!("https://h.example/x?token={canary}&b=2"),
            10.0,
            1_700_000_000.0,
            json!({"X-Note": format!("note {canary}")}),
        ));
        c.observe(&response_event(200, 10.1, json!({"X-Echo": canary})));
        let doc = c.to_har_value();
        let entry = &doc["log"]["entries"][0];
        assert_eq!(
            entry["request"]["url"],
            "https://h.example/x?token=[REDACTED:lbap-canary]&b=2"
        );
        assert_eq!(
            entry["request"]["queryString"][0]["value"],
            "[REDACTED:lbap-canary]"
        );
        assert_eq!(entry["request"]["queryString"][1]["value"], "2");
        assert_eq!(
            entry["request"]["headers"][0]["value"],
            "note [REDACTED:lbap-canary]"
        );
        assert_eq!(
            entry["response"]["headers"][0]["value"],
            "[REDACTED:lbap-canary]"
        );
        let rendered = doc.to_string();
        assert!(!rendered.contains(&canary), "canary leaked: {rendered}");
    }

    #[test]
    fn structured_cookie_arrays_export_empty() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://h.example/",
            10.0,
            1_700_000_000.0,
            json!({"Cookie": "a=1"}),
        ));
        c.observe(&response_event(200, 10.1, json!({"Set-Cookie": "b=2"})));
        let entry = &c.to_har_value()["log"]["entries"][0];
        assert_eq!(entry["request"]["cookies"], json!([]));
        assert_eq!(entry["response"]["cookies"], json!([]));
    }

    #[test]
    fn loading_failed_exports_status_zero_with_error() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://h.example/dead",
            10.0,
            1_700_000_000.0,
            json!({}),
        ));
        c.observe(&CdpEvent {
            method: "Network.loadingFailed".to_string(),
            params: json!({"requestId": "R-1", "errorText": "net::ERR_CONNECTION_REFUSED", "type": "Document"}),
            session_id: Some("S-1".to_string()),
        });
        let entry = &c.to_har_value()["log"]["entries"][0];
        assert_eq!(entry["response"]["status"], 0);
        assert_eq!(entry["_error"], "net::ERR_CONNECTION_REFUSED");
        // The failure reason IS the best status text a failed entry has
        // (more diagnostic than a bare "failed"); `_error` mirrors it.
        assert_eq!(
            entry["response"]["statusText"],
            "net::ERR_CONNECTION_REFUSED"
        );
    }

    #[test]
    fn standalone_failure_event_becomes_a_failed_entry() {
        let mut c = HarCollector::new();
        c.observe(&CdpEvent {
            method: "Network.loadingFailed".to_string(),
            params: json!({"requestId": "R-X", "errorText": "net::ERR_NAME_NOT_RESOLVED", "type": "Document"}),
            session_id: Some("S-1".to_string()),
        });
        assert_eq!(c.len(), 1, "an unmatched failure is forensics too");
        let entry = &c.to_har_value()["log"]["entries"][0];
        assert_eq!(entry["response"]["status"], 0);
        assert_eq!(entry["_error"], "net::ERR_NAME_NOT_RESOLVED");
        assert_eq!(entry["request"]["url"], "", "unknown stays honest-empty");
    }

    #[test]
    fn unmatched_request_is_never_dropped() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://h.example/orphan",
            10.0,
            1_700_000_000.0,
            json!({}),
        ));
        assert_eq!(c.len(), 1);
        let entry = &c.to_har_value()["log"]["entries"][0];
        assert_eq!(entry["request"]["url"], "https://h.example/orphan");
        assert_eq!(entry["response"]["status"], 0, "no response yet = honest 0");
    }

    #[test]
    fn wait_time_diffs_monotonic_cdp_timestamps() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://h.example/",
            10.0,
            1_700_000_000.0,
            json!({}),
        ));
        c.observe(&response_event(200, 10.25, json!({})));
        let entry = &c.to_har_value()["log"]["entries"][0];
        assert_eq!(entry["time"], 250.0);
        assert_eq!(entry["timings"]["wait"], 250.0);
    }

    #[test]
    fn wall_time_becomes_rfc3339_utc() {
        assert_eq!(
            wall_time_to_rfc3339(1_700_000_000.0),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(wall_time_to_rfc3339(0.0), "1970-01-01T00:00:00Z");
        assert_eq!(wall_time_to_rfc3339(951_782_400.0), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn unknown_methods_are_ignored() {
        let mut c = HarCollector::new();
        c.observe(&CdpEvent {
            method: "Page.screencastFrame".to_string(),
            params: json!({"data": "Zg=="}),
            session_id: None,
        });
        assert!(c.is_empty());
    }

    #[test]
    fn write_to_is_atomic_and_round_trips() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://h.example/f",
            10.0,
            1_700_000_000.0,
            json!({}),
        ));
        c.observe(&response_event(200, 10.1, json!({})));
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("session.har");
        c.write_to(&path).expect("write");
        assert!(!path.with_extension("har.tmp").exists(), "tmp must be gone");
        let doc: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(doc["log"]["version"], "1.2");
        assert_eq!(doc["log"]["creator"]["name"], "lbap-browser-runtime");
        assert_eq!(doc["log"]["entries"].as_array().expect("entries").len(), 1);
    }

    #[test]
    fn har_envelope_is_version_1_2_with_required_fields() {
        let mut c = HarCollector::new();
        c.observe(&request_event(
            "https://h.example/",
            10.0,
            1_700_000_000.0,
            json!({}),
        ));
        c.observe(&response_event(200, 10.1, json!({})));
        let doc = c.to_har_value();
        let entry = &doc["log"]["entries"][0];
        for field in [
            "startedDateTime",
            "time",
            "request",
            "response",
            "cache",
            "timings",
        ] {
            assert!(entry.get(field).is_some(), "missing HAR field {field}");
        }
        for field in [
            "method",
            "url",
            "httpVersion",
            "headers",
            "queryString",
            "cookies",
            "headersSize",
            "bodySize",
        ] {
            assert!(
                entry["request"].get(field).is_some(),
                "missing request field {field}"
            );
        }
        for field in [
            "status",
            "statusText",
            "httpVersion",
            "headers",
            "cookies",
            "content",
            "redirectURL",
            "headersSize",
            "bodySize",
        ] {
            assert!(
                entry["response"].get(field).is_some(),
                "missing response field {field}"
            );
        }
    }
}
