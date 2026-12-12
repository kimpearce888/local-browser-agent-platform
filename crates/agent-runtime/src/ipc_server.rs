//! Authenticated session IPC server (`lbap.ipc.v1`, PSD §3.1) — the
//! supervisor side of the Rust<->Python channel.
//!
//! Transport (M12-01): a Unix socket on `#[cfg(unix)]`; an EPHEMERAL
//! AUTHENTICATED LOOPBACK TCP endpoint on `#[cfg(windows)]`
//! (`127.0.0.1:0`, endpoint published as a one-time file next to the
//! token). The token file handshake is identical on both.
//!
//! Auth model (never argv): the server binds inside the session
//! directory (dir 0700 on Unix), generates a one-time 128-bit token and
//! writes it to `ipc.token` with mode 0600 (Unix perms; Windows relies
//! on the profile-local ACL). The worker reads the token from that file
//! and presents it in the `hello` frame. Defense-in-depth on Unix:
//! `SO_PEERCRED` verifies the peer's UID equals this process's UID
//! before any protocol byte is interpreted; on Windows the endpoint is
//! loopback-only and the one-time token IS the credential.
//! Exactly one worker connection is served per session at a time.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The listener/stream pair the session server speaks through.
#[cfg(unix)]
mod transport {
    use std::path::Path;

    pub type Listener = tokio::net::UnixListener;
    pub type Stream = tokio::net::UnixStream;

    /// Unix: bind the socket FILE (a stale one from a crashed session
    /// would fail bind — remove it first, mirroring the old inline code).
    pub fn bind_unix_or_tcp(socket_path: &Path) -> std::io::Result<Listener> {
        let _ = std::fs::remove_file(socket_path);
        Listener::bind(socket_path)
    }
}
#[cfg(not(unix))]
mod transport {
    use std::io::Write;
    use std::path::Path;

    pub type Listener = tokio::net::TcpListener;
    pub type Stream = tokio::net::TcpStream;

    /// Windows: bind an EPHEMERAL loopback endpoint and publish it into
    /// `socket_path` (a file whose content is `tcp:127.0.0.1:<port>`) —
    /// the worker's client reads that file instead of a socket path.
    /// NOTE: `tokio::net::TcpListener::bind` is ASYNC (unlike the sync
    /// `UnixListener::bind`), so bind via std + `from_std` to keep this
    /// fn sync like the unix twin.
    pub fn bind_unix_or_tcp(socket_path: &Path) -> std::io::Result<Listener> {
        let std_listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        std_listener.set_nonblocking(true)?;
        let listener = Listener::from_std(std_listener)?;
        let port = listener.local_addr()?.port();
        let mut f = std::fs::File::create(socket_path)?;
        writeln!(f, "tcp:127.0.0.1:{port}")?;
        Ok(listener)
    }
}
use transport::{Listener, Stream};

use crate::ipc::{encode_frame, FrameDecoder, IpcError, PROTOCOL_NAME};

/// 128 bits of OS randomness, hex-encoded (32 chars).
fn generate_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS RNG must never fail");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Protocol message type constants (shared verbatim with python/host_worker;
// the golden-vector tests on both sides assert the exact wire shapes).
// ---------------------------------------------------------------------------

pub const MSG_HELLO: &str = "hello";
pub const MSG_HELLO_OK: &str = "hello_ok";
pub const MSG_ERROR: &str = "error";
pub const MSG_RUN_START: &str = "run.start";
pub const MSG_RUN_ACCEPTED: &str = "run.accepted";
pub const MSG_RUN_TURN: &str = "run.turn";
pub const MSG_RUN_TURN_ACK: &str = "run.turn_ack";
pub const MSG_RUN_EVENT: &str = "run.event";
pub const MSG_RUN_EVENT_ACK: &str = "run.event_ack";
pub const MSG_RUN_DONE: &str = "run.done";
pub const MSG_RUN_DONE_ACK: &str = "run.done_ack";
pub const MSG_PING: &str = "ping";
pub const MSG_PONG: &str = "pong";
pub const MSG_SHUTDOWN: &str = "shutdown";
pub const MSG_BYE: &str = "bye";
/// Supervisor→worker follow-up delivery (ADR-021): the worker announces
/// readiness with `task.next` after a finished run; the supervisor
/// answers `task.push` (execute on the SAME agent runner — browser-use
/// `add_new_task()` continuation) or `bye` (queue empty).
pub const MSG_TASK_NEXT: &str = "task.next";
pub const MSG_TASK_PUSH: &str = "task.push";

pub const ERR_AUTH_FAILED: &str = "auth_failed";
pub const ERR_PROTOCOL_MISMATCH: &str = "protocol_mismatch";
pub const ERR_BAD_REQUEST: &str = "bad_request";
pub const ERR_INTERNAL: &str = "internal";

/// Legal run outcome strings on `run.done` (map to `RunState` terminals).
pub const OUTCOME_COMPLETED: &str = "completed";
pub const OUTCOME_FAILED: &str = "failed";
pub const OUTCOME_TIMED_OUT: &str = "timed_out";
pub const OUTCOME_CANCELLED: &str = "cancelled";

#[derive(Debug, thiserror::Error)]
pub enum IpcServerError {
    #[error("socket setup failed: {0}")]
    SocketSetup(String),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("framing: {0}")]
    Frame(#[from] IpcError),

    #[error("peer credentials rejected (uid mismatch or unavailable)")]
    PeerCredRejected,

    #[error("worker auth failed: {0}")]
    AuthFailed(String),

    #[error("protocol mismatch: {0}")]
    ProtocolMismatch(String),

    #[error("handler rejected request: {0}")]
    Handler(String),
}

/// Outcome of one served connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServedOutcome {
    /// Worker said `shutdown`; server replied `bye`.
    Shutdown,
    /// Worker simply closed the socket.
    ClientClosed,
}

/// A frame-oriented async reader wrapping the shared `FrameDecoder`.
struct FrameReader<R> {
    reader: R,
    decoder: FrameDecoder,
    queue: std::collections::VecDeque<Value>,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            decoder: FrameDecoder::new(),
            queue: std::collections::VecDeque::new(),
        }
    }

    /// Next complete message, or `None` on clean EOF. Partial frames at EOF
    /// are an error, never silently accepted.
    async fn next_frame(&mut self) -> Result<Option<Value>, IpcServerError> {
        loop {
            if let Some(msg) = self.queue.pop_front() {
                return Ok(Some(msg));
            }
            let mut chunk = [0u8; 8192];
            let n = self.reader.read(&mut chunk).await?;
            if n == 0 {
                return Ok(None);
            }
            self.queue.extend(self.decoder.feed(&chunk[..n])?);
        }
    }
}

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, msg: &Value) -> std::io::Result<()> {
    let bytes = encode_frame(msg).map_err(std::io::Error::other)?;
    writer.write_all(&bytes).await
}

/// Extract-and-verify the connecting process's UID (Unix defense-in-depth;
/// on Windows the ephemeral loopback endpoint + one-time token are the
/// whole credential story). macOS exposes the peer UID via `getpeereid`;
/// Linux/BSDs via `SO_PEERCRED` (`ucred` does not exist on apple targets).
#[cfg(target_os = "macos")]
fn peer_uid_is_self(stream: &StdUnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    unsafe {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        libc::getpeereid(fd, &mut uid, &mut gid) == 0 && uid == libc::getuid()
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn peer_uid_is_self(stream: &StdUnixStream) -> bool {
    use std::os::fd::AsRawFd;
    unsafe {
        let mut creds: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut creds).cast(),
            std::ptr::from_mut(&mut len).cast(),
        );
        rc == 0 && creds.uid == libc::getuid()
    }
}

/// Requests the server dispatches to the session handler. The handler owns
/// the durable side effects (run rows, events, state transitions).
pub trait SessionHandler: Send {
    /// Create (idempotently) a run for `task`; returns the run id.
    fn run_start(&mut self, task: &str, idempotency_key: Option<&str>) -> Result<String, String>;

    /// Record that the worker began executing a turn.
    fn run_turn(&mut self, run_id: &str, prompt: &str) -> Result<(), String>;

    /// Append one worker event; returns its durable monotonic sequence.
    fn run_event(&mut self, run_id: &str, event: &Value) -> Result<u64, String>;

    /// Finalize the run with `outcome`, optional result/usage payloads and
    /// the optional independent-judge verdict (M7-02, PSD §4 judgement).
    fn run_done(
        &mut self,
        run_id: &str,
        outcome: &str,
        final_result: Option<&str>,
        usage: Option<&Value>,
        judgement: Option<&Value>,
    ) -> Result<(), String>;
}

/// The supervisor's session directory: socket + one-time token.
pub struct SessionIpcServer {
    listener: Listener,
    token: String,
    /// Unix: the socket file path. Windows: the endpoint file whose
    /// CONTENT is `tcp:127.0.0.1:<port>` (the worker reads it).
    socket_path: PathBuf,
    token_file_path: PathBuf,
}

impl SessionIpcServer {
    /// Bind inside `session_dir` (created 0700), writing `ipc.token` 0600.
    pub fn bind(session_dir: &Path) -> Result<Self, IpcServerError> {
        Self::bind_with_socket_dir(session_dir, session_dir)
    }

    /// M10-07: a deep data root pushes `<run-dir>/ipc.sock` past the OS
    /// 107-byte Unix-socket limit ("path must be shorter than SUN_LEN")
    /// and the drive dies before run_start with the run stuck `created`.
    /// The caller may bind the socket in a SHORT dir (the user's runtime
    /// dir — private, and NOT under the sandbox tiers' private /tmp, so
    /// the sandboxed worker still sees it) while the workspace keeps the
    /// token file (the plan audit requires the token inside the
    /// workspace).
    pub fn bind_with_socket_dir(
        session_dir: &Path,
        socket_dir: &Path,
    ) -> Result<Self, IpcServerError> {
        std::fs::create_dir_all(session_dir).map_err(|e| {
            IpcServerError::SocketSetup(format!("create {}: {e}", session_dir.display()))
        })?;
        #[cfg(unix)]
        std::fs::set_permissions(session_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| IpcServerError::SocketSetup(format!("chmod 0700: {e}")))?;

        std::fs::create_dir_all(socket_dir).map_err(|e| {
            IpcServerError::SocketSetup(format!("create {}: {e}", socket_dir.display()))
        })?;
        let socket_name = session_dir
            .file_name()
            .map(|n| {
                let mut owned = n.to_os_string();
                owned.push(".sock");
                owned
            })
            .unwrap_or_else(|| std::ffi::OsString::from("session.sock"));
        let socket_path = socket_dir.join(socket_name);

        let listener = match transport::bind_unix_or_tcp(&socket_path) {
            Ok(l) => l,
            Err(e) => {
                return Err(IpcServerError::SocketSetup(format!(
                    "bind {}: {e}",
                    socket_path.display()
                )))
            }
        };

        let token = generate_token();
        let token_file_path = session_dir.join("ipc.token");
        std::fs::write(&token_file_path, &token)
            .map_err(|e| IpcServerError::SocketSetup(format!("write token: {e}")))?;
        #[cfg(unix)]
        std::fs::set_permissions(&token_file_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| IpcServerError::SocketSetup(format!("chmod 0600 token: {e}")))?;

        Ok(Self {
            listener,
            token,
            socket_path,
            token_file_path,
        })
    }

    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn token_file_path(&self) -> &Path {
        &self.token_file_path
    }

    /// Serve exactly one authenticated worker connection to completion.
    pub async fn serve_one(
        &self,
        handler: &mut dyn SessionHandler,
    ) -> Result<ServedOutcome, IpcServerError> {
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        self.serve_with_tasks(handler, rx).await
    }

    /// Serve a session that may receive follow-up tasks (ADR-021):
    /// on `task.next`, answer from `tasks` while it yields, then `bye`.
    pub async fn serve_with_tasks(
        &self,
        handler: &mut dyn SessionHandler,
        mut tasks: tokio::sync::mpsc::Receiver<(String, Option<String>)>,
    ) -> Result<ServedOutcome, IpcServerError> {
        let (stream, _addr) = self.listener.accept().await?;
        let std_stream = stream.into_std()?;

        // Defense-in-depth before any protocol byte: same-UID peers only
        // (Unix; on Windows the loopback endpoint + one-time token carry it).
        #[cfg(unix)]
        if !peer_uid_is_self(&std_stream) {
            return Err(IpcServerError::PeerCredRejected);
        }
        let stream = Stream::from_std(std_stream)?;

        let (read_half, mut write_half) = stream.into_split();
        let mut frames = FrameReader::new(read_half);

        // ---- hello handshake -------------------------------------------
        let hello = frames
            .next_frame()
            .await?
            .ok_or_else(|| IpcServerError::AuthFailed("connection closed before hello".into()))?;
        let presented_protocol = hello.get("protocol").and_then(Value::as_str).unwrap_or("");
        if presented_protocol != PROTOCOL_NAME {
            let msg = json!({
                "v": 1, "type": MSG_ERROR, "code": ERR_PROTOCOL_MISMATCH,
                "message": format!("expected protocol {PROTOCOL_NAME}, got {presented_protocol:?}")
            });
            let _ = write_frame(&mut write_half, &msg).await;
            return Err(IpcServerError::ProtocolMismatch(
                presented_protocol.to_string(),
            ));
        }
        let presented_token = hello.get("token").and_then(Value::as_str).unwrap_or("");
        if presented_token != self.token {
            let msg = json!({
                "v": 1, "type": MSG_ERROR, "code": ERR_AUTH_FAILED,
                "message": "one-time session token did not match"
            });
            let _ = write_frame(&mut write_half, &msg).await;
            return Err(IpcServerError::AuthFailed("token mismatch".into()));
        }
        write_frame(
            &mut write_half,
            &json!({ "v": 1, "type": MSG_HELLO_OK, "protocol": PROTOCOL_NAME }),
        )
        .await?;

        // ---- dispatch loop ----------------------------------------------
        loop {
            let Some(msg) = frames.next_frame().await? else {
                return Ok(ServedOutcome::ClientClosed);
            };
            let msg_type = msg.get("type").and_then(Value::as_str).unwrap_or("");
            match msg_type {
                MSG_PING => {
                    write_frame(&mut write_half, &json!({ "v": 1, "type": MSG_PONG })).await?
                }
                MSG_SHUTDOWN => {
                    write_frame(&mut write_half, &json!({ "v": 1, "type": MSG_BYE })).await?;
                    return Ok(ServedOutcome::Shutdown);
                }
                MSG_TASK_NEXT => match tasks.recv().await {
                    Some((task, key)) => {
                        let mut push = json!({ "v": 1, "type": MSG_TASK_PUSH, "task": task });
                        if let Some(k) = key {
                            push["idempotency_key"] = json!(k);
                        }
                        write_frame(&mut write_half, &push).await?;
                    }
                    None => {
                        // `bye` = "queue empty", NOT connection close (ADR-021):
                        // the worker answers with its own `shutdown`, which the
                        // dispatch loop handles below. Closing here would break
                        // the worker's shutdown write (broken pipe — caught by
                        // the M1 gate).
                        write_frame(&mut write_half, &json!({ "v": 1, "type": MSG_BYE })).await?;
                    }
                },
                MSG_RUN_START => {
                    let task = msg.get("task").and_then(Value::as_str).unwrap_or("");
                    if task.is_empty() {
                        write_frame(
                            &mut write_half,
                            &error_frame(ERR_BAD_REQUEST, "run.start requires a non-empty task"),
                        )
                        .await?;
                        continue;
                    }
                    let idem = msg.get("idempotency_key").and_then(Value::as_str);
                    match handler.run_start(task, idem) {
                        Ok(run_id) => {
                            write_frame(
                                &mut write_half,
                                &json!({ "v": 1, "type": MSG_RUN_ACCEPTED, "run_id": run_id }),
                            )
                            .await?
                        }
                        Err(e) => {
                            write_frame(&mut write_half, &error_frame(ERR_INTERNAL, &e)).await?;
                        }
                    }
                }
                MSG_RUN_TURN => match run_id_and_prompt(&msg) {
                    Ok((run_id, prompt)) => match handler.run_turn(&run_id, &prompt) {
                        Ok(()) => {
                            write_frame(
                                &mut write_half,
                                &json!({ "v": 1, "type": MSG_RUN_TURN_ACK, "run_id": run_id }),
                            )
                            .await?
                        }
                        Err(e) => {
                            write_frame(&mut write_half, &error_frame(ERR_INTERNAL, &e)).await?;
                        }
                    },
                    Err(e) => {
                        write_frame(&mut write_half, &error_frame(ERR_BAD_REQUEST, &e)).await?;
                    }
                },
                MSG_RUN_EVENT => {
                    let run_id = msg.get("run_id").and_then(Value::as_str).unwrap_or("");
                    let event = msg.get("event").cloned().unwrap_or(Value::Null);
                    match handler.run_event(run_id, &event) {
                        Ok(sequence) => {
                            write_frame(
                                &mut write_half,
                                &json!({
                                    "v": 1, "type": MSG_RUN_EVENT_ACK,
                                    "run_id": run_id, "sequence": sequence
                                }),
                            )
                            .await?
                        }
                        Err(e) => {
                            write_frame(&mut write_half, &error_frame(ERR_INTERNAL, &e)).await?;
                        }
                    }
                }
                MSG_RUN_DONE => {
                    let run_id = msg.get("run_id").and_then(Value::as_str).unwrap_or("");
                    let outcome = msg.get("status").and_then(Value::as_str).unwrap_or("");
                    let final_result = msg.get("final_result").and_then(Value::as_str);
                    let usage = msg.get("usage").filter(|v| !v.is_null());
                    // M7-02: structured judge verdict (absent on older
                    // workers — the field is optional, never required).
                    let judgement = msg.get("judgement").filter(|v| !v.is_null());
                    match handler.run_done(run_id, outcome, final_result, usage, judgement) {
                        Ok(()) => {
                            write_frame(
                                &mut write_half,
                                &json!({ "v": 1, "type": MSG_RUN_DONE_ACK, "run_id": run_id }),
                            )
                            .await?
                        }
                        Err(e) => {
                            write_frame(&mut write_half, &error_frame(ERR_INTERNAL, &e)).await?;
                        }
                    }
                }
                other => {
                    write_frame(
                        &mut write_half,
                        &error_frame(ERR_BAD_REQUEST, &format!("unknown message type {other:?}")),
                    )
                    .await?;
                }
            }
        }
    }
}

impl Drop for SessionIpcServer {
    fn drop(&mut self) {
        // The socket file must not outlive the server.
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

fn error_frame(code: &str, message: &str) -> Value {
    json!({ "v": 1, "type": MSG_ERROR, "code": code, "message": message })
}

fn run_id_and_prompt(msg: &Value) -> Result<(String, String), String> {
    let run_id = msg
        .get("run_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("run.turn requires run_id")?
        .to_string();
    let prompt = msg
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or("run.turn requires prompt")?
        .to_string();
    Ok((run_id, prompt))
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_handler::StorageSessionHandler;
    use core_domain::{EventKind, LbapId, RunState};
    use std::sync::Arc;
    use storage::engine::Db;
    use storage::events::EventStore;
    use storage::runs::RunStore;
    use tempfile::TempDir;
    use tokio::net::UnixStream;

    /// Test-side client speaking the same framing over a real UDS.
    struct TestClient {
        stream: UnixStream,
        queue: std::collections::VecDeque<Value>,
        decoder: FrameDecoder,
    }

    impl TestClient {
        async fn connect(server: &SessionIpcServer) -> Self {
            let stream = UnixStream::connect(server.socket_path())
                .await
                .expect("connect to session socket");
            Self {
                stream,
                queue: std::collections::VecDeque::new(),
                decoder: FrameDecoder::new(),
            }
        }

        async fn send(&mut self, msg: &Value) {
            let bytes = encode_frame(msg).expect("encode");
            self.stream.write_all(&bytes).await.expect("send");
        }

        async fn recv(&mut self) -> Value {
            loop {
                if let Some(msg) = self.queue.pop_front() {
                    return msg;
                }
                let mut chunk = [0u8; 8192];
                let n = self.stream.read(&mut chunk).await.expect("recv");
                assert!(n > 0, "connection closed while awaiting a frame");
                self.queue
                    .extend(self.decoder.feed(&chunk[..n]).expect("decode"));
            }
        }

        async fn hello(&mut self, token: &str, protocol: &str) {
            self.send(&json!({
                "v": 1, "type": MSG_HELLO, "protocol": protocol, "token": token
            }))
            .await;
        }

        async fn expect_type(&mut self, expected: &str) -> Value {
            let msg = self.recv().await;
            assert_eq!(msg["type"], expected, "unexpected frame: {msg}");
            msg
        }
    }

    async fn serve_with(
        server: &SessionIpcServer,
        handler: &mut dyn SessionHandler,
    ) -> Result<ServedOutcome, IpcServerError> {
        server.serve_one(handler).await
    }

    /// Cross-language golden vector: the Python suite asserts the SAME
    /// bytes (tests/test_ipc_client.py::test_golden_canonical_frame_bytes_match_rust).
    /// Canonical = JSON keys sorted (serde_json's BTreeMap order), no
    /// whitespace, raw UTF-8, 4-byte big-endian length prefix.
    #[test]
    fn golden_canonical_frame_bytes_match_python() {
        let golden = serde_json::json!({
            "protocol": PROTOCOL_NAME,
            "token": "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f",
            "type": MSG_HELLO,
            "v": 1
        });
        let bytes = encode_frame(&golden).expect("encode");
        assert_eq!(
            bytes,
            [
                b"\x00\x00\x00Z".as_slice(),
                br#"{"protocol":"lbap.ipc.v1","token":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","type":"hello","v":1}"#.as_slice(),
            ]
            .concat()
        );
    }

    #[tokio::test]
    async fn task_next_pushes_follow_up_then_bye() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");
        let (tx, rx) = tokio::sync::mpsc::channel(4);

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;
            // First task.next → the queued follow-up.
            client.send(&json!({ "v": 1, "type": MSG_TASK_NEXT })).await;
            let pushed = client.expect_type(MSG_TASK_PUSH).await;
            assert_eq!(pushed["task"], "follow-up-1");
            assert_eq!(pushed["idempotency_key"], "follow-1");
            // Queue drained → bye.
            client.send(&json!({ "v": 1, "type": MSG_TASK_NEXT })).await;
            client.expect_type(MSG_BYE).await;
        };

        tx.send(("follow-up-1".to_string(), Some("follow-1".to_string())))
            .await
            .expect("queue task");
        drop(tx); // empty queue → bye

        let outcome = tokio::join!(
            async {
                server
                    .serve_with_tasks(&mut RecordingHandler::default(), rx)
                    .await
            },
            client_flow
        )
        .0;
        // The session ended after the drained bye. Both endings are legal:
        // the worker's own shutdown (Shutdown) or the client dropping the
        // socket right after (ClientClosed). The M1 gate asserts the
        // worker's polite path strictly.
        assert!(matches!(
            outcome.expect("serve"),
            ServedOutcome::Shutdown | ServedOutcome::ClientClosed
        ));
    }

    #[tokio::test]
    async fn hello_ping_pong_and_shutdown_flow() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;
            client.send(&json!({ "v": 1, "type": MSG_PING })).await;
            client.expect_type(MSG_PONG).await;
            client.send(&json!({ "v": 1, "type": MSG_SHUTDOWN })).await;
            client.expect_type(MSG_BYE).await;
        };

        let outcome = tokio::join!(
            async { serve_with(&server, &mut RecordingHandler::default()).await },
            client_flow
        )
        .0;

        assert_eq!(outcome.expect("serve"), ServedOutcome::Shutdown);
    }

    #[tokio::test]
    async fn wrong_token_is_rejected_with_auth_failed() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello("not-the-token", PROTOCOL_NAME).await;
            let err = client.expect_type(MSG_ERROR).await;
            assert_eq!(err["code"], ERR_AUTH_FAILED);
        };

        let result = tokio::join!(
            async { serve_with(&server, &mut RecordingHandler::default()).await },
            client_flow
        )
        .0;

        let err = result.expect_err("auth must fail");
        assert!(matches!(err, IpcServerError::AuthFailed(_)));
    }

    #[tokio::test]
    async fn wrong_protocol_is_rejected_before_token_check() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), "other.protocol.v9").await;
            let err = client.expect_type(MSG_ERROR).await;
            assert_eq!(err["code"], ERR_PROTOCOL_MISMATCH);
        };

        let result = tokio::join!(
            async { serve_with(&server, &mut RecordingHandler::default()).await },
            client_flow
        )
        .0;

        let err = result.expect_err("protocol must mismatch");
        assert!(matches!(err, IpcServerError::ProtocolMismatch(_)));
    }

    /// Captures calls for non-storage handler tests.
    #[derive(Default)]
    struct RecordingHandler {
        started: Vec<(String, Option<String>)>,
        turns: Vec<(String, String)>,
        events: Vec<(String, Value)>,
        done: Vec<(String, String, Option<String>)>,
        next_seq: u64,
    }

    impl SessionHandler for RecordingHandler {
        fn run_start(
            &mut self,
            task: &str,
            idempotency_key: Option<&str>,
        ) -> Result<String, String> {
            self.started
                .push((task.to_string(), idempotency_key.map(String::from)));
            Ok("00000000-0000-7000-8000-000000000001".to_string())
        }
        fn run_turn(&mut self, run_id: &str, prompt: &str) -> Result<(), String> {
            self.turns.push((run_id.to_string(), prompt.to_string()));
            Ok(())
        }
        fn run_event(&mut self, run_id: &str, event: &Value) -> Result<u64, String> {
            self.next_seq += 1;
            self.events.push((run_id.to_string(), event.clone()));
            Ok(self.next_seq)
        }
        fn run_done(
            &mut self,
            run_id: &str,
            outcome: &str,
            final_result: Option<&str>,
            _usage: Option<&Value>,
            _judgement: Option<&Value>,
        ) -> Result<(), String> {
            self.done.push((
                run_id.to_string(),
                outcome.to_string(),
                final_result.map(String::from),
            ));
            Ok(())
        }
    }

    #[tokio::test]
    async fn full_run_lifecycle_persists_rows_events_and_terminal_state() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");
        let db = Arc::new(Db::open_in_memory().expect("db"));
        let project = LbapId::generate();
        let session = LbapId::generate();
        let mut handler = StorageSessionHandler::new(Arc::clone(&db), project, session);

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;

            client
                .send(&json!({
                    "v": 1, "type": MSG_RUN_START,
                    "task": "buy the ticket", "idempotency_key": "attempt-1"
                }))
                .await;
            let accepted = client.expect_type(MSG_RUN_ACCEPTED).await;
            let run_id = accepted["run_id"].as_str().expect("run_id").to_string();

            client
                .send(&json!({ "v": 1, "type": MSG_RUN_TURN, "run_id": run_id, "prompt": "go" }))
                .await;
            client.expect_type(MSG_RUN_TURN_ACK).await;

            client
                .send(&json!({
                    "v": 1, "type": MSG_RUN_EVENT, "run_id": run_id,
                    "event": { "step": 1, "action": "click#buy" }
                }))
                .await;
            let ack1 = client.expect_type(MSG_RUN_EVENT_ACK).await;
            // Sequences are monotonic per run across ALL events; the first
            // worker event lands after created + state changes + turn start.
            let seq1 = ack1["sequence"].as_u64().expect("sequence");
            assert!(seq1 >= 6, "worker events come after the lifecycle events");
            client
                .send(&json!({
                    "v": 1, "type": MSG_RUN_EVENT, "run_id": run_id,
                    "event": { "step": 2, "action": "type card" }
                }))
                .await;
            let ack2 = client.expect_type(MSG_RUN_EVENT_ACK).await;
            assert_eq!(ack2["sequence"].as_u64(), Some(seq1 + 1), "monotonic");

            client
                .send(&json!({
                    "v": 1, "type": MSG_RUN_DONE, "run_id": run_id,
                    "status": OUTCOME_COMPLETED,
                    "final_result": "ticket bought",
                    "usage": { "steps": 2 }
                }))
                .await;
            client.expect_type(MSG_RUN_DONE_ACK).await;
            client.send(&json!({ "v": 1, "type": MSG_SHUTDOWN })).await;
            client.expect_type(MSG_BYE).await;
            run_id
        };

        let (serve_result, run_id) = tokio::join!(
            async { serve_with(&server, &mut handler).await },
            client_flow
        );
        serve_result.expect("serve");

        let parsed = LbapId::parse(&run_id).expect("run id");
        let row = RunStore::get(&db, parsed)
            .expect("get")
            .expect("row exists");
        assert_eq!(row.run_status, RunState::Completed);
        assert!(row.is_done);
        assert_eq!(row.final_result.as_deref(), Some("ticket bought"));
        assert_eq!(row.usage, Some(json!({ "steps": 2 })));
        // ADR-012: success is judged separately, never implied by completion.
        assert_eq!(row.is_successful, None);

        let events = EventStore::list_for_run(&db, parsed).expect("events");
        let kinds: Vec<EventKind> = events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::RunCreated,
                EventKind::RunStateChanged, // created->validating
                EventKind::RunStateChanged, // validating->queued
                EventKind::RunStateChanged, // queued->provisioning
                EventKind::RunStateChanged, // provisioning->running
                EventKind::LlmTurnStarted,
                EventKind::RunOutputItem,
                EventKind::RunOutputItem,
                EventKind::RunCompleted,
            ]
        );
        assert_eq!(events[5].payload_json["prompt_chars"], 2);
        assert_eq!(events[6].payload_json["step"], 1);
    }

    #[tokio::test]
    async fn idempotent_run_start_returns_the_same_run_without_retransitions() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");
        let db = Arc::new(Db::open_in_memory().expect("db"));
        let mut handler =
            StorageSessionHandler::new(Arc::clone(&db), LbapId::generate(), LbapId::generate());

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;

            for _ in 0..2 {
                client
                    .send(&json!({
                        "v": 1, "type": MSG_RUN_START,
                        "task": "retryable task", "idempotency_key": "same-key"
                    }))
                    .await;
            }
            let first = client.expect_type(MSG_RUN_ACCEPTED).await;
            let second = client.expect_type(MSG_RUN_ACCEPTED).await;
            client.send(&json!({ "v": 1, "type": MSG_SHUTDOWN })).await;
            client.expect_type(MSG_BYE).await;
            (first["run_id"].clone(), second["run_id"].clone())
        };

        let (serve_result, (first, second)) = tokio::join!(
            async { serve_with(&server, &mut handler).await },
            client_flow
        );
        serve_result.expect("serve");
        assert_eq!(first, second, "idempotency key returns the same run");

        let run = LbapId::parse(first.as_str().expect("id")).expect("parse");
        let row = RunStore::get(&db, run).expect("get").expect("row");
        assert_eq!(row.run_status, RunState::Queued, "no double transition");
        let events = EventStore::list_for_run(&db, run).expect("events");
        assert_eq!(events.len(), 3, "created + 2 state changes, exactly once");
    }

    #[tokio::test]
    async fn unknown_outcome_yields_internal_error_frame_not_a_crash() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");
        let db = Arc::new(Db::open_in_memory().expect("db"));
        let mut handler =
            StorageSessionHandler::new(Arc::clone(&db), LbapId::generate(), LbapId::generate());

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;
            client
                .send(&json!({ "v": 1, "type": MSG_RUN_START, "task": "t" }))
                .await;
            let accepted = client.expect_type(MSG_RUN_ACCEPTED).await;
            let run_id = accepted["run_id"].as_str().expect("id").to_string();
            client
                .send(&json!({
                    "v": 1, "type": MSG_RUN_DONE, "run_id": run_id,
                    "status": "exploded_spectacularly"
                }))
                .await;
            let err = client.expect_type(MSG_ERROR).await;
            assert_eq!(err["code"], ERR_INTERNAL);
            client.send(&json!({ "v": 1, "type": MSG_SHUTDOWN })).await;
            client.expect_type(MSG_BYE).await;
        };

        let (serve_result, ()) = tokio::join!(
            async { serve_with(&server, &mut handler).await },
            client_flow
        );
        serve_result.expect("serve continues after handler errors");
    }

    #[tokio::test]
    async fn unknown_message_type_gets_bad_request_and_connection_survives() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;
            client
                .send(&json!({ "v": 1, "type": "warp.drive", "n": 9 }))
                .await;
            let err = client.expect_type(MSG_ERROR).await;
            assert_eq!(err["code"], ERR_BAD_REQUEST);
            client.send(&json!({ "v": 1, "type": MSG_PING })).await;
            client.expect_type(MSG_PONG).await;
            client.send(&json!({ "v": 1, "type": MSG_SHUTDOWN })).await;
            client.expect_type(MSG_BYE).await;
        };

        let (serve_result, ()) = tokio::join!(
            async { serve_with(&server, &mut RecordingHandler::default()).await },
            client_flow
        );
        serve_result.expect("serve");
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected_without_allocating() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");

        let client_flow = async {
            let mut client = TestClient::connect(&server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;
            // Declare 64 MiB without sending a payload.
            let huge = (33u32 * 1024 * 1024).to_be_bytes();
            client.stream.write_all(&huge).await.expect("write len");
            // Server must close on us.
            let mut buf = [0u8; 64];
            let n = client.stream.read(&mut buf).await.expect("read");
            assert_eq!(n, 0, "server closed the connection");
        };

        let result = tokio::join!(
            async { serve_with(&server, &mut RecordingHandler::default()).await },
            client_flow
        )
        .0;

        let err = result.expect_err("oversized frame must error");
        assert!(matches!(
            err,
            IpcServerError::Frame(IpcError::FrameTooLarge(_, _))
        ));
    }

    #[tokio::test]
    async fn socket_and_token_permissions_are_tight_and_drop_cleans_up() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().expect("tmpdir");
        let socket_path;
        {
            let server = SessionIpcServer::bind(tmp.path()).expect("bind");
            socket_path = server.socket_path().to_path_buf();
            let dir_mode = std::fs::metadata(tmp.path())
                .expect("dir")
                .permissions()
                .mode();
            assert_eq!(dir_mode & 0o777, 0o700, "session dir must be 0700");
            let token_mode = std::fs::metadata(server.token_file_path())
                .expect("token file")
                .permissions()
                .mode();
            assert_eq!(token_mode & 0o777, 0o600, "token file must be 0600");
            assert_eq!(server.token().len(), 32);
            assert!(socket_path.exists(), "socket exists while bound");
        }
        assert!(!socket_path.exists(), "socket file removed on drop");
    }

    #[tokio::test]
    async fn server_accepts_a_new_worker_after_the_previous_one_finished() {
        let tmp = TempDir::new().expect("tmpdir");
        let server = SessionIpcServer::bind(tmp.path()).expect("bind");

        async fn one_worker(server: &SessionIpcServer) {
            let mut client = TestClient::connect(server).await;
            client.hello(server.token(), PROTOCOL_NAME).await;
            client.expect_type(MSG_HELLO_OK).await;
            client.send(&json!({ "v": 1, "type": MSG_SHUTDOWN })).await;
            client.expect_type(MSG_BYE).await;
        }

        let mut handler = RecordingHandler::default();
        for _ in 0..2 {
            let (res, ()) = tokio::join!(
                async { serve_with(&server, &mut handler).await },
                one_worker(&server)
            );
            res.expect("each worker is served");
        }
    }
}
