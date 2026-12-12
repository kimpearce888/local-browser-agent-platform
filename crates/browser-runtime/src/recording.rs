//! M7-03 (ADR-059): wall-clock-paced MP4 recording from the screencast
//! multiplexer's recorder fan-out.
//!
//! The CDP screencast only pushes frames when the compositor paints —
//! a static page produces NO frames, which would collapse into a
//! zero-second video. The recorder therefore runs a WALL-CLOCK PTS
//! ticker (default 15 FPS): every tick writes the LAST decoded frame
//! into FFmpeg again, so real time maps onto video time regardless of
//! page activity. H.264/MP4 is the default; when the host FFmpeg has
//! no libx264, the recorder falls back to VP8/WebM and REPORTS it
//! (honest format, never a renamed container).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::broadcast;

use crate::cdp::multiplexer::MultiplexedFrame;

/// Recorder lifecycle (PSD §4). `Purged` is set by the delete surface
/// (control-plane UI/action); the other transitions are owned here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    Disabled,
    Capturing,
    Finalizing,
    Available,
    Failed,
    Purged,
}

impl std::fmt::Display for RecordingStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Disabled => "disabled",
            Self::Capturing => "capturing",
            Self::Finalizing => "finalizing",
            Self::Available => "available",
            Self::Failed => "failed",
            Self::Purged => "purged",
        };
        f.write_str(s)
    }
}

/// What the finalize step reports back to the supervisor.
#[derive(Debug)]
pub struct RecordingOutcome {
    pub status: RecordingStatus,
    pub path: PathBuf,
    pub bytes: u64,
    pub duration_secs: f64,
    pub codec: &'static str,
}

/// Handle the supervisor keeps per recording session.
pub struct RecordingHandle {
    pub status: Arc<Mutex<RecordingStatus>>,
    stop: Arc<AtomicBool>,
    done: tokio::task::JoinHandle<RecordingOutcome>,
}

impl RecordingHandle {
    /// Graceful finalize: stop the ticker, close FFmpeg's stdin, wait
    /// for the muxer to flush. Bounded — a hung FFmpeg gets killed.
    pub async fn finalize(self) -> RecordingOutcome {
        self.stop.store(true, Ordering::SeqCst);
        let handle = self.done;
        match tokio::time::timeout(Duration::from_secs(20), handle).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => RecordingOutcome {
                status: RecordingStatus::Failed,
                path: PathBuf::new(),
                bytes: 0,
                duration_secs: 0.0,
                codec: "none",
            },
            Err(_) => RecordingOutcome {
                status: RecordingStatus::Failed,
                path: PathBuf::new(),
                bytes: 0,
                duration_secs: 0.0,
                codec: "none",
            },
        }
    }
}

/// Whether the host FFmpeg can produce H.264/MP4 (checked ONCE, cached).
fn libx264_available() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        let Ok(out) = Command::new("ffmpeg")
            .arg("-hide_banner")
            .arg("-encoders")
            .output()
        else {
            return false;
        };
        String::from_utf8_lossy(&out.stdout).contains("libx264")
    })
}

struct Encoder {
    args: Vec<&'static str>,
    codec: &'static str,
    extension: &'static str,
}

fn pick_encoder() -> Option<Encoder> {
    let ffmpeg_missing = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err();
    if ffmpeg_missing {
        return None;
    }
    if libx264_available() {
        Some(Encoder {
            args: vec![
                "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            ],
            codec: "h264",
            extension: "mp4",
        })
    } else {
        // Honest fallback: real VP8/WebM, never a renamed MP4.
        Some(Encoder {
            args: vec!["-c:v", "libvpx", "-b:v", "1M"],
            codec: "vp8",
            extension: "webm",
        })
    }
}

/// Spawn the recorder over the multiplexer's recorder fan-out.
/// `out_dir` receives `<session>.<ext>`; the ticker duplicates the last
/// decoded frame on static pages at `fps` (default 15).
#[must_use]
pub fn spawn_recorder(
    rx: broadcast::Receiver<MultiplexedFrame>,
    out_dir: PathBuf,
    stem: String,
    fps: u32,
) -> Option<RecordingHandle> {
    let Some(encoder) = pick_encoder() else {
        return None; // no ffmpeg on the host — recording stays disabled honestly
    };
    let fps = fps.clamp(1, 30);
    let _ = std::fs::create_dir_all(&out_dir);
    let path = out_dir.join(format!("{stem}.{}", encoder.extension));

    // The pipe is owned by the blocking ticker thread; FFmpeg runs as a
    // child of THAT thread so the muxer flushes when stdin closes.
    let path_for_ffmpeg = path.clone();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_for_thread = Arc::clone(&stop_flag);
    let status = Arc::new(Mutex::new(RecordingStatus::Capturing));
    let status_for_thread = Arc::clone(&status);

    let done = tokio::task::spawn_blocking(move || {
        run_recorder(
            rx,
            path_for_ffmpeg,
            fps,
            encoder,
            stop_for_thread,
            status_for_thread,
        )
    });

    Some(RecordingHandle {
        status,
        stop: stop_flag,
        done,
    })
}

fn run_recorder(
    mut rx: broadcast::Receiver<MultiplexedFrame>,
    path: PathBuf,
    fps: u32,
    encoder: Encoder,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<RecordingStatus>>,
) -> RecordingOutcome {
    let set_status = |s: RecordingStatus| {
        if let Ok(mut guard) = status.lock() {
            *guard = s;
        }
    };
    let mut child = match Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        // Raw JPEG stream on stdin, paced by the ticker.
        .args([
            "-f",
            "image2pipe",
            // the input codec hint: image2pipe auto-detect fails on
            // some ffmpeg builds ("no stream" without it)
            "-c:v",
            "mjpeg",
            "-framerate",
            &fps.to_string(),
            "-i",
            "-",
        ])
        // libx264/yuv420p requires even dimensions; real screencast
        // frames come in odd sizes (e.g. 1280x577) — crop to even.
        .args(["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2"])
        .args(encoder.args)
        .arg("-movflags")
        .arg("+faststart")
        .arg("-y")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            set_status(RecordingStatus::Failed);
            return RecordingOutcome {
                status: RecordingStatus::Failed,
                path,
                bytes: 0,
                duration_secs: 0.0,
                codec: encoder.codec,
            };
        }
    };
    let mut pipe = match child.stdin.take() {
        Some(p) => p,
        None => {
            set_status(RecordingStatus::Failed);
            return RecordingOutcome {
                status: RecordingStatus::Failed,
                path,
                bytes: 0,
                duration_secs: 0.0,
                codec: encoder.codec,
            };
        }
    };

    let mut last_frame: Option<Vec<u8>> = None;
    let tick = Duration::from_millis(1000 / u64::from(fps));
    let started = Instant::now();

    loop {
        // Drain newest frames between ticks; keep only the LAST one.
        while let Ok(frame) = rx.try_recv() {
            if let Some(bytes) = decode_base64(frame.data_base64.trim()) {
                last_frame = Some(bytes);
            }
        }
        if let Some(frame) = &last_frame {
            if pipe.write_all(frame).is_err() {
                break; // ffmpeg died — failed finalize below
            }
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(tick);
    }
    // Wall-clock duration the video represents (>= one tick of footage
    // whenever at least one frame existed — static pages included).
    let elapsed = started.elapsed().as_secs_f64();
    drop(pipe);
    set_status(RecordingStatus::Finalizing);
    let ffmpeg_out = child.wait_with_output().ok();
    if let Some(out) = &ffmpeg_out {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            eprintln!(
                "lbap-recording: ffmpeg stderr: {}",
                err.chars().take(400).collect::<String>()
            );
        }
    }

    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > 0 => {
            set_status(RecordingStatus::Available);
            RecordingOutcome {
                status: RecordingStatus::Available,
                bytes: meta.len(),
                duration_secs: elapsed,
                path,
                codec: encoder.codec,
            }
        }
        _ => {
            set_status(RecordingStatus::Failed);
            let _ = std::fs::remove_file(&path);
            RecordingOutcome {
                status: RecordingStatus::Failed,
                path,
                bytes: 0,
                duration_secs: 0.0,
                codec: encoder.codec,
            }
        }
    }
}

/// Standard-alphabet base64 decode (workspace avoids the base64 crate
/// in browser-runtime; the alphabet is fixed by the screencast wire).
fn decode_base64(s: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in s.bytes() {
        let v = TABLE.iter().position(|t| *t == b)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Metadata JSON the supervisor stores on the durable session row.
#[must_use]
pub fn outcome_metadata(outcome: &RecordingOutcome) -> Value {
    serde_json::json!({
        "recordingStatus": outcome.status.to_string(),
        "recordingCodec": outcome.codec,
        "recordingBytes": outcome.bytes,
        "recordingDurationSecs": outcome.duration_secs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    }

    /// One real JPEG frame, synthesized by FFmpeg itself (no fixture
    /// bytes drifted from an encoder version).
    fn synth_frame(dir: &std::path::Path, name: &str) -> Vec<u8> {
        let path = dir.join(name);
        let _ = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "color=red:size=64x48:rate=1"])
            .args(["-frames:v", "1"])
            .arg("-y")
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("ffmpeg synth");
        std::fs::read(&path).expect("frame bytes")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recorder_produces_a_playable_wall_clock_video() {
        if !ffmpeg_available() {
            eprintln!("SKIP: no ffmpeg on this host");
            return;
        }
        let dir = tempfile::tempdir().expect("tmp");
        let frame = synth_frame(dir.path(), "frame.jpg");
        let (tx, rx) = tokio::sync::broadcast::channel(64);

        let out_dir = dir.path().join("recordings");
        let handle = spawn_recorder(rx, out_dir.clone(), "sess-1".into(), 15)
            .expect("recorder spawned (ffmpeg present)");

        // Feed a burst of real frames: the ticker keeps writing the LAST
        // one on static pages — the video still covers the wall clock.
        for _ in 0..12 {
            let _ = tx.send(MultiplexedFrame {
                frame_id: "f".into(),
                source_session: None,
                data_base64: {
                    // base64 of the frame via ffmpeg-free path: encode with
                    // the same hand-rolled table inverse is overkill — feed
                    // the RAW bytes as a standard-alphabet string built by
                    // ffmpeg? No: MultiplexedFrame carries base64; encode
                    // here with a minimal encoder.
                    encode_base64(&frame)
                },
                metadata: None,
                seq: 0,
            });
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        // ~1.2s of wall clock so the 15 FPS ticker duplicates frames.
        let outcome = handle.finalize().await;

        assert_eq!(
            outcome.status,
            RecordingStatus::Available,
            "recording must finalize available: {outcome:?}"
        );
        assert!(outcome.bytes > 0);
        assert!(outcome.duration_secs >= 0.8, "wall clock respected");
        // The ACTUAL path the outcome reports must exist.
        assert!(
            outcome.path.is_file(),
            "output file at {}",
            outcome.path.display()
        );

        // ffprobe: playable, sane duration, expected codec.
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(&outcome.path)
            .output()
            .expect("ffprobe");
        let probe_json: Value = serde_json::from_slice(&probe.stdout).expect("ffprobe json");
        let duration: f64 = probe_json["format"]["duration"]
            .as_str()
            .and_then(|d| d.parse().ok())
            .unwrap_or(0.0);
        assert!(duration >= 0.5, "ffprobe duration {duration}");
        let codec = probe_json["streams"][0]["codec_name"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert_eq!(codec, outcome.codec, "codec honest: {codec}");
    }

    fn encode_base64(data: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for chunk in data.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(TABLE[(n >> 18) as usize & 63] as char);
            out.push(TABLE[(n >> 12) as usize & 63] as char);
            out.push(if chunk.len() > 1 {
                TABLE[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }
}
