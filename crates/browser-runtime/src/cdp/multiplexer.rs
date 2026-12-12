//! The single CDP Frame & Event Multiplexer (PSD §3.3, TODO M1-04, ADR-014).
//!
//! Exactly one `Page.startScreencast` stream exists per browser and the
//! multiplexer owns it exclusively (Agent/Viewer scopes are policy-denied
//! from the screencast methods; see `capability::MULTIPLEXER_OWNED_METHODS`).
//! Each `Page.screencastFrame` event is fanned out to subscribers over
//! bounded broadcast channels — a slow subscriber observes an explicit
//! `Lagged` (dropped-frames count) rather than stalling the socket reader —
//! and is ACKed to Chromium immediately after fan-out enqueue, keeping the
//! encoder producing without an unbounded in-flight queue. The event
//! subscription is taken BEFORE `Page.startScreencast` is sent, so the very
//! first frame can never be lost to a subscribe race.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::broadcast;

use super::gateway::{CdpError, ScopedSender};
use super::message::{CdpEvent, ScreencastFrame};

/// Viewer fan-out capacity (JPEG/WebP frames for the Live Viewer WS).
pub const VIEWER_CAPACITY: usize = 64;
/// Recorder fan-out capacity (wall-clock-paced MP4 recorder consumes these).
pub const RECORDER_CAPACITY: usize = 128;

/// What the multiplexer asks Chromium to encode.
#[derive(Debug, Clone)]
pub struct ScreencastConfig {
    /// "jpeg" (default) or "png".
    pub format: String,
    /// JPEG quality 0-100 (ignored for png).
    pub quality: u8,
    /// Optional viewport clamp (CSS px), e.g. 1280x720.
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    /// Capture every Nth frame (1 = all).
    pub every_nth_frame: u32,
}

impl Default for ScreencastConfig {
    fn default() -> Self {
        Self {
            format: "jpeg".to_string(),
            quality: 60,
            max_width: Some(1280),
            max_height: Some(720),
            every_nth_frame: 1,
        }
    }
}

impl ScreencastConfig {
    fn to_params(&self) -> Value {
        let mut params = serde_json::json!({
            "format": self.format,
            "everyNthFrame": self.every_nth_frame,
        });
        if self.format == "jpeg" {
            params["quality"] = Value::from(self.quality);
        }
        if let Some(w) = self.max_width {
            params["maxWidth"] = Value::from(w);
        }
        if let Some(h) = self.max_height {
            params["maxHeight"] = Value::from(h);
        }
        params
    }
}

/// A frame handed to fan-out subscribers.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiplexedFrame {
    pub frame_id: String,
    pub data_base64: String,
    pub metadata: Option<Value>,
    /// The CDP page session that produced this frame — the tab the
    /// viewer displays. Human takeover input targets it.
    pub source_session: Option<String>,
    /// Monotonic sequence within this multiplexer instance.
    pub seq: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum MultiplexerError {
    #[error("screencast is already active — the multiplexer owns exactly one stream")]
    AlreadyActive,

    #[error("screencast is not active")]
    NotActive,

    #[error("gateway error: {0}")]
    Gateway(#[from] CdpError),
}

/// Owns the single screencast stream and fans frames out.
pub struct ScreencastMultiplexer {
    system: ScopedSender,
    viewer_tx: broadcast::Sender<MultiplexedFrame>,
    recorder_tx: broadcast::Sender<MultiplexedFrame>,
    secondary_tx: broadcast::Sender<MultiplexedFrame>,
    seq: Arc<AtomicU64>,
    active: bool,
}

impl ScreencastMultiplexer {
    pub fn new(system: ScopedSender) -> Self {
        Self::with_capacities(system, VIEWER_CAPACITY, RECORDER_CAPACITY)
    }

    /// Test seam: small capacities make backpressure observable quickly.
    pub fn with_capacities(
        system: ScopedSender,
        viewer_capacity: usize,
        recorder_capacity: usize,
    ) -> Self {
        let (viewer_tx, _) = broadcast::channel(viewer_capacity.max(1));
        let (recorder_tx, _) = broadcast::channel(recorder_capacity.max(1));
        let (secondary_tx, _) = broadcast::channel(recorder_capacity.max(1));
        Self {
            system,
            viewer_tx,
            recorder_tx,
            secondary_tx,
            seq: Arc::new(AtomicU64::new(0)),
            active: false,
        }
    }

    /// Subscribe the scoped SECONDARY observer (M4-04, ADR-044 §2) to
    /// frame copies. The scope must explicitly allow `screencast.frames`
    /// — a checkout-interception scope (three CDP events only) is
    /// REFUSED here with the typed error: subscription outside the
    /// scope cannot happen.
    ///
    /// # Errors
    /// `EventOutOfScope` when the scope does not cover frame fan-out.
    pub fn subscribe_secondary(
        &self,
        scope: &crate::control_lease::ObserverScope,
    ) -> Result<broadcast::Receiver<MultiplexedFrame>, crate::control_lease::ControlLeaseError>
    {
        if scope.allows_event("screencast.frames") {
            Ok(self.secondary_tx.subscribe())
        } else {
            Err(crate::control_lease::ControlLeaseError::EventOutOfScope(
                "screencast.frames".to_string(),
            ))
        }
    }

    /// Subscribe to the viewer fan-out (adaptive quality/FPS shaping is the
    /// Live Viewer endpoint's job in a later task; this is the raw stream).
    pub fn subscribe_viewer(&self) -> broadcast::Receiver<MultiplexedFrame> {
        self.viewer_tx.subscribe()
    }

    /// Subscribe to the recorder fan-out (wall-clock pacing in the recorder).
    pub fn subscribe_recorder(&self) -> broadcast::Receiver<MultiplexedFrame> {
        self.recorder_tx.subscribe()
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Start the (single) screencast stream and begin pumping frames.
    pub async fn activate(&mut self, config: ScreencastConfig) -> Result<(), MultiplexerError> {
        if self.active {
            return Err(MultiplexerError::AlreadyActive);
        }
        // Subscribe BEFORE starting the stream: no frame can be lost to a
        // subscribe race.
        let events = self.system.subscribe_events();
        self.system
            .send("Page.startScreencast", Some(config.to_params()))
            .await?
            .into_ok()?;
        self.active = true;
        self.spawn_pump(events, config);
        Ok(())
    }

    /// Resolve the agent's ACTIVE page target (the tab the takeover sees).
    /// `latest_created` — the most recently OBSERVED page-target creation —
    /// wins: `new_tab` does not reorder `Target.getTargets`, so the first
    /// attached page is often the ORIGINAL tab (the Live Viewer would
    /// follow the wrong tab forever). Returns (targetId, None) when the
    /// target is UNCHANGED (no new attach — the caller keeps its session),
    /// or (targetId, Some(session)) after attaching a fresh page session
    /// for a NEW target.
    async fn resolve_active_page(
        system: &crate::cdp::gateway::ScopedSender,
        current_target: Option<&str>,
        latest_created: Option<&str>,
    ) -> Result<(String, Option<String>), crate::cdp::gateway::CdpError> {
        let targets = system.send("Target.getTargets", None).await?.into_ok()?;
        let infos = targets
            .get("targetInfos")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                crate::cdp::gateway::CdpError::Parse(
                    "Target.getTargets result missing targetInfos".into(),
                )
            })?;
        let is_page = |t: &Value| t.get("type").and_then(|v| v.as_str()) == Some("page");
        let latest_alive = latest_created
            .filter(|id| {
                infos
                    .iter()
                    .any(|t| is_page(t) && t.get("targetId").and_then(|v| v.as_str()) == Some(*id))
            })
            .map(|id| id.to_string());
        let target_id = latest_alive
            .or_else(|| {
                infos
                    .iter()
                    .find(|t| {
                        is_page(t) && t.get("attached").and_then(|v| v.as_bool()) == Some(true)
                    })
                    .and_then(|t| t.get("targetId").and_then(|v| v.as_str()))
                    .map(str::to_string)
            })
            .or_else(|| {
                infos
                    .iter()
                    .find(|t| is_page(t))
                    .and_then(|t| t.get("targetId").and_then(|v| v.as_str()))
                    .map(str::to_string)
            })
            .ok_or(crate::cdp::gateway::CdpError::NoPageTarget)?;
        if current_target == Some(target_id.as_str()) {
            return Ok((target_id, None)); // unchanged — keep the session
        }
        let attached = system
            .send(
                "Target.attachToTarget",
                Some(serde_json::json!({ "targetId": target_id, "flatten": true })),
            )
            .await?
            .into_ok()?;
        let session = attached
            .get("sessionId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                crate::cdp::gateway::CdpError::Parse(
                    "attachToTarget result missing sessionId".into(),
                )
            })?
            .to_string();
        Ok((target_id, Some(session)))
    }

    fn spawn_pump(&self, events: broadcast::Receiver<CdpEvent>, config: ScreencastConfig) {
        let viewer_tx = self.viewer_tx.clone();
        let recorder_tx = self.recorder_tx.clone();
        let secondary_tx = self.secondary_tx.clone();
        let seq = Arc::clone(&self.seq);
        let system = self.system.clone();
        tokio::spawn(async move {
            let mut events = events;
            // The screencast must FOLLOW the agent's active page: `new_tab`
            // destroys the original target and the Live Viewer would freeze
            // on the last frame of a dead tab (M11 audit finding). Track the
            // watched target, re-acquire on destruction and on every tick.
            let mut current_target: Option<String> = None;
            let mut current_session: Option<String> = None;
            // The newest page target the agent created (new_tab): the
            // tab the takeover must show. Cleared when it is destroyed.
            let mut latest_created: Option<String> = None;
            // Every page target ever seen (tick diffing): browser-use's
            // `new_tab` emits NO targetCreated on this connection and its
            // pages show attached=false, so a newcomer is discovered by
            // DIFFING Target.getTargets across ticks (run-34 evidence).
            let mut known_targets: Vec<String> = Vec::new();
            let params = config.to_params();
            // interval_at, NOT interval: tokio's `interval` fires at
            // t = 0, so the FIRST getTargets diff raced the mock CDP
            // server's scripted session (and the flaky
            // slow_subscriber test) before the screencast attach —
            // the first tick belongs at +6s like every other one.
            let mut follow = tokio::time::interval_at(
                tokio::time::Instant::now() + std::time::Duration::from_secs(6),
                std::time::Duration::from_secs(6),
            );
            follow.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = follow.tick() => {
                        let page_ids: Vec<String> = match system.send("Target.getTargets", None).await {
                            Ok(reply) => reply
                                .into_ok()
                                .ok()
                                .and_then(|v| v.get("targetInfos").cloned())
                                .and_then(|v| v.as_array().cloned())
                                .map(|arr| {
                                    arr.iter()
                                        .filter(|t| {
                                            t.get("type").and_then(|x| x.as_str()) == Some("page")
                                        })
                                        .filter_map(|t| {
                                            t.get("targetId").and_then(|x| x.as_str()).map(str::to_string)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            Err(err) => {
                                eprintln!("[multiplexer] follow tick: {err}");
                                Vec::new()
                            }
                        };
                        let pre_known = known_targets.clone();
                        for id in &page_ids {
                            if !known_targets.contains(id) {
                                known_targets.push(id.clone());
                            }
                        }
                        let newcomers: Vec<&String> = page_ids
                            .iter()
                            .filter(|id| !pre_known.contains(*id))
                            .collect();
                        let chosen: Option<String> = if pre_known.is_empty() {
                            // First tick: the agent's CURRENT tab is the one
                            // it attached to.
                            match Self::resolve_active_page(
                                &system,
                                None,
                                latest_created.as_deref(),
                            )
                            .await
                            {
                                Ok((target_id, _)) => Some(target_id),
                                Err(_) => None,
                            }
                        } else if let Some(n) = newcomers.last() {
                            // A new page appeared since the last tick — the
                            // agent drives IT now (new_tab).
                            Some((*n).clone())
                        } else if current_target
                            .as_deref()
                            .map(|c| page_ids.iter().any(|p| p == c))
                            .unwrap_or(false)
                        {
                            None // unchanged
                        } else {
                            // The watched target vanished without a
                            // targetDestroyed reaching us — newest remaining.
                            page_ids.last().cloned()
                        };
                        if let Some(target_id) = chosen {
                            if current_target.as_deref() != Some(target_id.as_str()) {
                                if let Some(old) = current_session.take() {
                                    let _ = system
                                        .send_session("Page.stopScreencast", None, &old)
                                        .await;
                                }
                                match system
                                    .send(
                                        "Target.attachToTarget",
                                        Some(serde_json::json!({
                                            "targetId": target_id,
                                            "flatten": true
                                        })),
                                    )
                                    .await
                                {
                                    Ok(reply) => {
                                        let session = reply
                                            .into_ok()
                                            .ok()
                                            .and_then(|v| {
                                                v.get("sessionId").and_then(|x| x.as_str()).map(str::to_string)
                                            });
                                        if let Some(session) = session {
                                            match system
                                                .send_session(
                                                    "Page.startScreencast",
                                                    Some(params.clone()),
                                                    &session,
                                                )
                                                .await
                                            {
                                                Ok(_) => {
                                                    eprintln!(
                                                        "[multiplexer] screencast follows active target {target_id}"
                                                    );
                                                    current_target = Some(target_id);
                                                    current_session = Some(session);
                                                }
                                                Err(err) => {
                                                    eprintln!("[multiplexer] recast failed: {err}");
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!("[multiplexer] attach for recast failed: {err}");
                                    }
                                }
                            }
                        }
                    }
                    event = events.recv() => {
                        let event = match event {
                            Ok(event) => event,
                            Err(broadcast::error::RecvError::Lagged(n)) => {
                                // Honest: report the drop count, keep going.
                                eprintln!("[multiplexer] event channel lagged, {n} events dropped");
                                continue;
                            }
                            Err(broadcast::error::RecvError::Closed) => return,
                        };
                        if event.method.starts_with("Target.") {
                            eprintln!("[multiplexer] evt {}", event.method);
                        }
                        if event.method == "Target.targetCreated" {
                            let info = event.params.get("targetInfo");
                            let is_page = info
                                .and_then(|t| t.get("type"))
                                .and_then(|v| v.as_str())
                                == Some("page");
                            let tid = info
                                .and_then(|t| t.get("targetId"))
                                .and_then(|v| v.as_str());
                            if is_page {
                                if let Some(tid) = tid {
                                    if latest_created.as_deref() != Some(tid) {
                                        latest_created = Some(tid.to_string());
                                    }
                                }
                            }
                            continue;
                        }
                        if event.method == "Target.targetDestroyed" {
                            let destroyed =
                                event.params.get("targetId").and_then(|v| v.as_str());
                            if destroyed.is_some() && latest_created.as_deref() == destroyed {
                                latest_created = None;
                            }
                            if destroyed.is_some()
                                && current_target.as_deref() == destroyed
                            {
                                eprintln!(
                                    "[multiplexer] screencast target destroyed — re-acquiring"
                                );
                                current_target = None;
                                current_session = None;
                                if let Ok((target_id, Some(session))) =
                                    Self::resolve_active_page(&system, None, None).await
                                {
                                    if system
                                        .send_session(
                                            "Page.startScreencast",
                                            Some(params.clone()),
                                            &session,
                                        )
                                        .await
                                        .is_ok()
                                    {
                                        current_target = Some(target_id);
                                        current_session = Some(session);
                                    }
                                }
                            }
                            continue;
                        }
                        let frame = match ScreencastFrame::try_from(&event) {
                            Ok(f) => f,
                            Err(_) => {
                                #[cfg(feature = "cdp_debug")]
                                {
                                    let dump =
                                        serde_json::to_string(&event.params).unwrap_or_default();
                                    let short: String = dump.chars().take(300).collect();
                                    eprintln!(
                                        "[multiplexer] skip {}: params={}",
                                        event.method, short
                                    );
                                }
                                continue; // not a screencast frame
                            }
                        };
                        // Fan out first, ack immediately after enqueue — the
                        // bounded broadcast IS the backpressure boundary.
                        let source_session = frame.source_session.clone();
                        let out = MultiplexedFrame {
                            frame_id: if frame.frame_id.is_empty() {
                                frame
                                    .frame_number
                                    .map(|n| n.to_string())
                                    .unwrap_or_default()
                            } else {
                                frame.frame_id.clone()
                            },
                            data_base64: frame.data_base64,
                            metadata: frame.metadata,
                            source_session: source_session.clone(),
                            seq: seq.fetch_add(1, Ordering::Relaxed),
                        };
                        #[cfg(feature = "cdp_debug")]
                        eprintln!(
                            "[multiplexer] frame seq={} bytes={} viewers={} recorders={}",
                            out.seq,
                            out.data_base64.len(),
                            viewer_tx.receiver_count(),
                            recorder_tx.receiver_count()
                        );
                        let _ = viewer_tx.send(out.clone());
                        let _ = secondary_tx.send(out.clone());
                        let _ = recorder_tx.send(out);
                        // Wire-generation-aware ack: 158+ wants the frame
                        // NUMBER (integer sessionId); legacy wants frameId.
                        let ack_params = if let Some(n) = frame.frame_number {
                            serde_json::json!({ "sessionId": n })
                        } else {
                            serde_json::json!({ "frameId": frame.frame_id })
                        };
                        if let Some(src) = source_session.as_ref() {
                            if let Err(err) = system
                                .send_session("Page.screencastFrameAck", Some(ack_params), src)
                                .await
                            {
                                eprintln!("[multiplexer] ack failed: {err}");
                            }
                        } else if let Err(err) = system
                            .send("Page.screencastFrameAck", Some(ack_params))
                            .await
                        {
                            eprintln!("[multiplexer] ack failed: {err}");
                        }
                    }
                }
            }
        });
    }

    /// Stop the stream. Stopping twice is `NotActive` (honest, not silent).
    pub async fn deactivate(&mut self) -> Result<(), MultiplexerError> {
        if !self.active {
            return Err(MultiplexerError::NotActive);
        }
        self.system
            .send("Page.stopScreencast", None)
            .await?
            .into_ok()?;
        self.active = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::gateway::CdpGateway;
    use crate::cdp::mock::{script_attach, spawn_mock_cdp, MockAction};
    use serde_json::json;
    use std::time::Duration;

    async fn mock_and_gateway() -> (
        crate::cdp::mock::MockCdp,
        Arc<CdpGateway>,
        ScreencastMultiplexer,
    ) {
        let mock = spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url)
            .await
            .expect("gateway connects");
        let mux = ScreencastMultiplexer::new(gateway.system_sender());
        (mock, gateway, mux)
    }

    fn frame_event(frame_id: &str, seq_data: &str) -> String {
        json!({
            "method": "Page.screencastFrame",
            "sessionId": "S-1",
            "params": { "frameId": frame_id, "data": seq_data,
                        "metadata": { "pageScaleFactor": 1.0 } }
        })
        .to_string()
    }

    #[tokio::test]
    async fn activate_fans_out_frames_and_acks_immediately() {
        let (mock, _gateway, mut mux) = mock_and_gateway().await;
        let mut viewer = mux.subscribe_viewer();
        let mut recorder = mux.subscribe_recorder();

        script_attach(&mock, "T-page-1", "S-1").await;
        let (cap_tx, mut cap_rx) = tokio::sync::mpsc::channel(4);
        mock.perform(MockAction::ExpectMethod {
            method: "Page.startScreencast",
            result: json!({}),
            capture: Some(cap_tx),
        })
        .await;
        mock.perform(MockAction::Emit(frame_event("frame-1", "AAAA")))
            .await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.screencastFrameAck",
            result: json!({}),
            capture: None,
        })
        .await;

        mux.activate(ScreencastConfig::default())
            .await
            .expect("activate");
        assert!(mux.is_active());

        // The start command carried the multiplexer's encoding config.
        let start_req = cap_rx.recv().await.expect("capture");
        assert_eq!(start_req["params"]["format"], "jpeg");
        assert_eq!(start_req["params"]["quality"], 60);
        assert_eq!(start_req["params"]["maxWidth"], 1280);
        assert_eq!(start_req["params"]["maxHeight"], 720);
        assert_eq!(start_req["params"]["everyNthFrame"], 1);

        // Both fan-out channels receive the frame; ack used the frameId.
        let v = tokio::time::timeout(Duration::from_secs(2), viewer.recv())
            .await
            .expect("viewer frame")
            .expect("viewer ok");
        assert_eq!(v.frame_id, "frame-1");
        assert_eq!(v.data_base64, "AAAA");
        assert_eq!(v.seq, 0);
        assert!(v.metadata.is_some());
        let r = tokio::time::timeout(Duration::from_secs(2), recorder.recv())
            .await
            .expect("recorder frame")
            .expect("recorder ok");
        assert_eq!(r, v, "recorder receives the same frames");

        assert_eq!(
            mock.problems(),
            Vec::<String>::new(),
            "one startScreencast, one ack with the right frameId"
        );
    }

    #[tokio::test]
    async fn double_activate_refused_deactivate_stops_stream() {
        let (mock, _gateway, mut mux) = mock_and_gateway().await;
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.startScreencast",
            result: json!({}),
            capture: None,
        })
        .await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.stopScreencast",
            result: json!({}),
            capture: None,
        })
        .await;

        mux.activate(ScreencastConfig::default())
            .await
            .expect("first activate");
        let err = mux
            .activate(ScreencastConfig::default())
            .await
            .expect_err("second activate refused");
        assert!(matches!(err, MultiplexerError::AlreadyActive));

        mux.deactivate().await.expect("deactivate");
        assert!(!mux.is_active());
        let err = mux.deactivate().await.expect_err("double stop honest");
        assert!(matches!(err, MultiplexerError::NotActive));
        assert_eq!(
            mock.problems(),
            Vec::<String>::new(),
            "exactly one start + one stop"
        );
    }

    #[tokio::test]
    async fn slow_subscriber_lags_honestly_while_acks_continue() {
        let mock = spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url)
            .await
            .expect("gateway connects");
        // Capacity-2 viewer channel; the test never receives during the burst.
        let mut mux = ScreencastMultiplexer::with_capacities(gateway.system_sender(), 2, 2);
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.startScreencast",
            result: json!({}),
            capture: None,
        })
        .await;

        let mut viewer = mux.subscribe_viewer();
        mux.activate(ScreencastConfig::default())
            .await
            .expect("activate");

        // Burst 4 frames into the capacity-2 channel without receiving.
        for i in 1..=4 {
            mock.perform(MockAction::Emit(frame_event(&format!("f{i}"), "D")))
                .await;
            mock.perform(MockAction::ExpectMethod {
                method: "Page.screencastFrameAck",
                result: json!({}),
                capture: None,
            })
            .await;
        }

        // Sync with the mock: ack4 processed ⟹ the pump already fanned out
        // every frame — the lag is now established deterministically.
        mock.barrier().await;

        // The burst was consumed while the viewer never received: the first
        // recv reports the honest lag (2 dropped), then the retained newest
        // frames flow.
        // Battery rounds run test binaries in parallel — under CPU
        // contention the pump can exceed a 3 s deadline (round-3 flake).
        // The lag is deterministic AFTER the barrier; only the WALL CLOCK
        // was tight. 15 s keeps the assertion, drops the race.
        let lag = tokio::time::timeout(Duration::from_secs(15), viewer.recv())
            .await
            .expect("viewer outcome")
            .expect_err("capacity-2 with 4 frames must lag");
        assert_eq!(lag, broadcast::error::RecvError::Lagged(2));
        let f3 = tokio::time::timeout(Duration::from_secs(10), viewer.recv())
            .await
            .expect("f3")
            .expect("f3 ok");
        assert_eq!(f3.frame_id, "f3");
        let f4 = tokio::time::timeout(Duration::from_secs(2), viewer.recv())
            .await
            .expect("f4")
            .expect("f4 ok");
        assert_eq!(f4.frame_id, "f4");
        assert_eq!(f4.seq, 3);

        // Acks continued for every frame regardless of subscriber lag.
        assert_eq!(
            mock.problems(),
            Vec::<String>::new(),
            "all 4 frames acked, none swallowed silently"
        );
    }

    #[tokio::test]
    async fn non_screencast_events_are_ignored_by_the_pump() {
        let (mock, _gateway, mut mux) = mock_and_gateway().await;
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.startScreencast",
            result: json!({}),
            capture: None,
        })
        .await;
        // Unrelated events must not produce frames or acks.
        mock.perform(MockAction::Emit(
            json!({"method": "Page.frameStartedLoading", "sessionId": "S-1",
                   "params": {"frameId": "x"}})
            .to_string(),
        ))
        .await;
        mock.perform(MockAction::Emit(
            json!({"method": "Target.targetCreated",
                   "params": {"targetInfo": {"targetId": "t", "type": "page"}}})
            .to_string(),
        ))
        .await;

        mux.activate(ScreencastConfig::default())
            .await
            .expect("activate");
        // Give the pump a moment to (not) act on unrelated events; then a
        // real frame still flows — proving the pump survived the noise.
        mock.perform(MockAction::Emit(frame_event("frame-ok", "QQ==")))
            .await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.screencastFrameAck",
            result: json!({}),
            capture: None,
        })
        .await;
        let mut viewer = mux.subscribe_viewer();
        let v = tokio::time::timeout(Duration::from_secs(2), viewer.recv())
            .await
            .expect("frame after noise")
            .expect("frame ok");
        assert_eq!(v.frame_id, "frame-ok");
        assert_eq!(mock.problems(), Vec::<String>::new());
    }
}
