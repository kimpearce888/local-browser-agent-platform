/**
 * M11-04: the right inspector — three tabs:
 *   Files (workspace tree, download, archive.zip, preview drawer)
 *   Browser (live canvas over the viewer WS + takeover lease)
 *   Recording & HAR (video player + redacted HAR table)
 */
import { useCallback, useEffect, useRef, useState } from "react";
import {
  Download,
  FileCode2,
  FileJson,
  FileText,
  ImageIcon,
  KeyRound,
  SquareArrowOutUpRight,
  X,
} from "lucide-react";
import { api, type WorkspaceFile } from "../api";

type Tab = "files" | "browser" | "recording";

export default function Inspector({
  sessionId,
  workspaceId,
  browserVisible,
  tab,
  setTab,
  toast,
}: {
  sessionId: string;
  workspaceId: string | null;
  browserVisible: boolean;
  tab: Tab;
  setTab: (t: Tab) => void;
  toast: (m: string) => void;
}) {
  return (
    <aside className="flex w-[380px] shrink-0 flex-col border-l border-hairline bg-canvas">
      <div className="flex items-center gap-1 border-b border-hairline px-2 py-2">
        <TabButton active={tab === "browser"} onClick={() => setTab("browser")} label="Browser" dot={browserVisible} />
        <TabButton active={tab === "files"} onClick={() => setTab("files")} label="Files" />
        <TabButton active={tab === "recording"} onClick={() => setTab("recording")} label="Recording & HAR" />
      </div>
      {tab === "browser" && <BrowserPane sessionId={sessionId} toast={toast} />}
      {tab === "files" && <FilesPane workspaceId={workspaceId} toast={toast} />}
      {tab === "recording" && <RecordingPane sessionId={sessionId} toast={toast} />}
    </aside>
  );
}

function TabButton({
  active,
  onClick,
  label,
  dot,
}: {
  active: boolean;
  onClick: () => void;
  label: string;
  dot?: boolean;
}) {
  return (
    <button
      className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-[12.5px] ${
        active ? "bg-pill font-medium text-ink" : "text-muted hover:bg-pill/70"
      }`}
      onClick={onClick}
    >
      {label}
      {dot && <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />}
    </button>
  );
}

// ------------------------------------------------------------ Files pane

function FilesPane({
  workspaceId,
  toast,
}: {
  workspaceId: string | null;
  toast: (m: string) => void;
}) {
  const [files, setFiles] = useState<WorkspaceFile[]>([]);
  const [preview, setPreview] = useState<WorkspaceFile | null>(null);
  // M13-01 (D2): the preview previously sent the file PATH as the
  // fileId route segment — parse_id rejected it and the drawer always
  // showed a 400 toast. It now fetches the REAL path-based endpoint and
  // renders by content type (D32): images as <img> blobs, HTML in a
  // sandboxed iframe, text/code as <pre>, other binaries as an honest
  // metadata + download card.
  const [previewState, setPreviewState] = useState<
    { kind: "image"; url: string } | { kind: "html"; html: string } | { kind: "text"; text: string } | { kind: "binary" } | { kind: "error"; message: string } | null
  >(null);

  const load = useCallback(async () => {
    if (!workspaceId) return;
    try {
      const doc = await api.workspaceFiles(workspaceId);
      setFiles(doc.files ?? []);
    } catch {
      setFiles([]);
    }
  }, [workspaceId]);

  useEffect(() => {
    void load();
    const t = setInterval(() => void load(), 4000);
    return () => clearInterval(t);
  }, [load]);

  useEffect(() => {
    if (!preview || !workspaceId) return;
    const url = api.fileDownloadUrl(workspaceId, preview.path);
    const key = localStorage.getItem("lbap.apiKey");
    let revoked: string | null = null;
    void (async () => {
      try {
        const res = await fetch(url, {
          headers: key ? { "X-Browser-Use-API-Key": key } : undefined,
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const ctype = res.headers.get("content-type") ?? "";
        if (/^image\//.test(ctype)) {
          const blob = await res.blob();
          revoked = URL.createObjectURL(blob);
          setPreviewState({ kind: "image", url: revoked });
        } else if (/text\/html|application\/xhtml/.test(ctype)) {
          setPreviewState({ kind: "html", html: await res.text() });
        } else if (/^text\/|json|xml|javascript|yaml|csv/.test(ctype) || isTextLikePath(preview.path)) {
          setPreviewState({ kind: "text", text: await res.text() });
        } else {
          setPreviewState({ kind: "binary" });
        }
      } catch (e) {
        setPreviewState({ kind: "error", message: String(e) });
      }
    })();
    return () => {
      if (revoked) URL.revokeObjectURL(revoked);
    };
  }, [preview, workspaceId]);

  if (!workspaceId) {
    return (
      <div className="px-4 py-8 text-[12.5px] text-muted">
        Files appear once the session binds a workspace (first run).
      </div>
    );
  }
  const groups = groupFiles(files);
  return (
    <div className="thin-scroll relative flex-1 overflow-y-auto px-3 py-3">
      <div className="mb-2 flex items-center justify-between">
        <span className="text-[12px] text-muted">{files.length} files</span>
        {/* M13-01 (D6): <a download> cannot carry the auth header — under
            an enabled gate archive.zip 401'd. fetch -> Blob -> anchor. */}
        <button
          className="flex items-center gap-1.5 rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] font-medium hover:bg-pill"
          onClick={() => {
            void api
              .downloadBlob(api.archiveUrl(workspaceId), "workspace-archive.zip")
              .catch((e) => toast(String(e)));
          }}
        >
          <Download size={13} /> Download all
        </button>
      </div>
      {Object.entries(groups).map(([dir, items]) => (
        <div key={dir} className="mb-3">
          <div className="mb-1 text-[11.5px] font-medium text-muted">{dir}</div>
          {items.map((f) => (
            <button
              key={f.path}
              className="group flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[12.5px] hover:bg-pill"
              onClick={() => {
                setPreviewState(null);
                setPreview(f);
              }}
            >
              <FileIcon name={f.path} />
              <span className="min-w-0 flex-1 truncate">{f.path}</span>
              <span className="shrink-0 text-[11px] tabular-nums text-muted">
                {humanBytes(f.size)}
              </span>
              <span
                role="button"
                aria-label={`Download ${f.path}`}
                className="rounded p-1 text-muted opacity-0 hover:text-ink group-hover:opacity-100"
                onClick={(e) => {
                  e.stopPropagation();
                  void api
                    .downloadBlob(api.fileDownloadUrl(workspaceId, f.path), f.path.split("/").pop() || "file")
                    .catch((err) => toast(String(err)));
                }}
              >
                <Download size={13} />
              </span>
            </button>
          ))}
        </div>
      ))}
      {files.length === 0 && (
        <div className="px-1 py-6 text-[12.5px] text-muted">
          Nothing yet — agent outputs land here after each turn.
        </div>
      )}

      {preview && (
        <div className="absolute inset-0 z-10 flex flex-col bg-white">
          <div className="flex items-center justify-between border-b border-hairline px-3 py-2">
            <span className="truncate text-[12.5px] font-medium">{preview.path}</span>
            <button aria-label="Close preview" className="rounded p-1 text-muted hover:bg-pill" onClick={() => setPreview(null)}>
              <X size={14} />
            </button>
          </div>
          <div className="flex-1 overflow-hidden">
            {previewState?.kind === "image" && (
              <div className="grid h-full place-items-center overflow-auto bg-[repeating-conic-gradient(#f3f4f6_0%_25%,#fff_0%_50%)] bg-[length:16px_16px] p-4">
                <img
                  src={previewState.url}
                  alt={`Preview of ${preview.path}`}
                  className="max-h-full max-w-full rounded-lg border border-hairline bg-white shadow-sm"
                />
              </div>
            )}
            {previewState?.kind === "html" && (
              <iframe
                title="Preview"
                sandbox=""
                className="h-full w-full border-0"
                srcDoc={previewState.html}
              />
            )}
            {previewState?.kind === "text" && (
              <pre className="thin-scroll h-full overflow-auto whitespace-pre-wrap px-3 py-2 text-[12px]">
                {previewState.text || "…"}
              </pre>
            )}
            {previewState?.kind === "binary" && (
              <div className="grid h-full place-items-center px-6">
                <div className="rounded-2xl border border-dashed border-hairline px-6 py-8 text-center">
                  <FileIcon name={preview.path} />
                  <div className="mt-2 text-[13px] font-medium">No inline preview</div>
                  <div className="mt-1 text-[12px] text-muted">
                    {preview.path} — {humanBytes(preview.size)} binary file. Download it to open with a local app.
                  </div>
                </div>
              </div>
            )}
            {previewState?.kind === "error" && (
              <div className="px-4 py-8 text-center text-[12.5px] text-red-600">
                Preview failed — {previewState.message}
              </div>
            )}
            {!previewState && (
              <div className="px-4 py-8 text-center text-[12.5px] text-muted">Loading preview…</div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

function groupFiles(files: WorkspaceFile[]): Record<string, WorkspaceFile[]> {
  const groups: Record<string, WorkspaceFile[]> = {};
  for (const f of files) {
    const dir = f.path.includes("/") ? f.path.split("/").slice(0, -1).join("/") : "(workspace root)";
    (groups[dir] ??= []).push(f);
  }
  return groups;
}

// M13-01 (D32): servers that do not send a precise content-type still get
// an honest text preview for known text-like extensions.
function isTextLikePath(path: string): boolean {
  return /\.(md|txt|log|json|jsonl|ya?ml|toml|csv|tsv|xml|html?|htm|css|js|jsx|ts|tsx|py|rs|sh|mdx)$/i.test(
    path,
  );
}

function FileIcon({ name }: { name: string }) {
  if (/\.(html?|md)$/.test(name)) return <FileCode2 size={14} className="text-muted" />;
  if (/\.(json|csv)$/.test(name)) return <FileJson size={14} className="text-muted" />;
  if (/\.(png|jpe?g|gif|webp|svg)$/.test(name)) return <ImageIcon size={14} className="text-muted" />;
  return <FileText size={14} className="text-muted" />;
}

function humanBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${Math.round(n / 1024)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

// --------------------------------------------------------- Browser pane

function BrowserPane({
  sessionId,
  toast,
}: {
  sessionId: string;
  toast: (m: string) => void;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [controlling, setControlling] = useState(false);
  const wsRef = useRef<WebSocket | null>(null);
  // Fill-credential popover state (v2.0.3): vault METADATA only — the
  // secret value itself never round-trips through this component.
  const [fillOpen, setFillOpen] = useState(false);
  const [secrets, setSecrets] = useState<Array<Record<string, unknown>>>([]);
  const [secretId, setSecretId] = useState("");
  const [selector, setSelector] = useState("");
  const [filling, setFilling] = useState(false);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    let ws: WebSocket | null = null;
    let disposed = false;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    // The session's browser attaches a moment AFTER the studio opens —
    // the first WS upgrade answers 404 until then. Reconnect honestly
    // instead of leaving a dead pane the user can only fix by
    // switching tabs away and back.
    const connect = () => {
      if (disposed) return;
      try {
        ws = new WebSocket(api.viewerStreamUrl(sessionId));
      } catch (e) {
        toast(`viewer: ${e}`);
        return;
      }
      wsRef.current = ws;
      ws.onmessage = (ev) => {
        try {
          const frame = JSON.parse(ev.data as string);
          if (frame.kind === "frame" && typeof frame.data_base64 === "string" && ctx) {
            const img = new Image();
            img.onload = () => {
              canvas.width = img.width;
              canvas.height = img.height;
              ctx.drawImage(img, 0, 0);
            };
            img.src = `data:image/jpeg;base64,${frame.data_base64}`;
          } else if (frame.kind === "lease" && frame.accepted) {
            console.log("[takeover] accepted -> controlling=true");
            setControlling(true);
            canvas.focus();
          } else if (frame.kind === "lease" && frame.released) {
            console.log("[takeover] released -> controlling=false");
            setControlling(false);
          } else if (frame.kind !== "frame") {
            console.log("[takeover] lease msg:", JSON.stringify(frame));
          }
        } catch {
          /* ignore malformed frames */
        }
      };
      ws.onclose = () => {
        wsRef.current = null;
        if (!disposed) retryTimer = setTimeout(connect, 2000);
      };
    };
    connect();
    return () => {
      disposed = true;
      if (retryTimer) clearTimeout(retryTimer);
      ws?.close();
      wsRef.current = null;
    };
  }, [sessionId, toast]);

  const sendControl = useCallback((kind: "take_control" | "release") => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ kind }));
  }, []);

  const sendInput = useCallback(
    (input: Record<string, unknown>) => {
      const ws = wsRef.current;
      if (!ws || ws.readyState !== WebSocket.OPEN || !controlling) return;
      ws.send(JSON.stringify({ kind: "input", input }));
    },
    [controlling],
  );

  const forward = useCallback(
    (
      eventType: "mousePressed" | "mouseReleased" | "mouseMoved",
      ev: React.PointerEvent<HTMLCanvasElement> | React.WheelEvent<HTMLCanvasElement>,
    ) => {
      console.log("[takeover] pointer", eventType, "controlling=", controlling);
      if (!controlling) return;
      const canvas = canvasRef.current;
      if (!canvas) return;
      const rect = canvas.getBoundingClientRect();
      const x = Math.round((ev.clientX - rect.left) * (canvas.width / rect.width));
      const y = Math.round((ev.clientY - rect.top) * (canvas.height / rect.height));
      if ("deltaY" in ev) {
        sendInput({
          type: "wheel",
          deltaX: Math.round(ev.deltaX),
          deltaY: Math.round(ev.deltaY),
          x,
          y,
        });
        return;
      }
      sendInput({
        type: "mouse",
        event_type: eventType,
        x,
        y,
        button: ev.button === 2 ? "right" : ev.button === 1 ? "middle" : "left",
        click_count: eventType === "mousePressed" ? 1 : 0,
      });
    },
    [controlling, sendInput],
  );

  // M11 audit: REAL keyboard takeover — printable characters become a
  // text-bearing keyDown (+ keyUp); Enter carries "\r" so form
  // submission actually fires on the remote page.
  const forwardKey = useCallback(
    (ev: React.KeyboardEvent<HTMLCanvasElement>, down: boolean) => {
      if (!controlling) return;
      const k = ev.key;
      if (k.length === 1 && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
        sendInput({
          type: "key",
          event_type: down ? "keyDown" : "keyUp",
          key: k,
          code: ev.code,
          text: down ? k : undefined,
          modifiers: 0,
        });
        return;
      }
      if (k === "Enter") {
        sendInput({
          type: "key",
          event_type: down ? "keyDown" : "keyUp",
          key: "Enter",
          code: "Enter",
          text: down ? "\r" : undefined,
          modifiers: 0,
        });
        return;
      }
      if (k === "Backspace" || k === "Tab" || k === "Escape" || k.startsWith("Arrow")) {
        sendInput({ type: "key", event_type: down ? "keyDown" : "keyUp", key: k, code: ev.code, modifiers: 0 });
      }
    },
    [controlling, sendInput],
  );

  // The canvas only receives keys while it holds DOM focus — the takeover
  // pointer clicks routinely blur it, silently killing every keystroke
  // (M11 audit: the takeover form submitted EMPTY). While the human holds
  // the lease, keys are captured at WINDOW level (capture phase) and never
  // reach the studio's own inputs.
  useEffect(() => {
    if (!controlling) return;
    const forwardRaw = (ev: KeyboardEvent, down: boolean) => {
      const k = ev.key;
      if (k.length === 1 && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
        sendInput({
          type: "key",
          event_type: down ? "keyDown" : "keyUp",
          key: k,
          code: ev.code,
          text: down ? k : undefined,
          modifiers: 0,
        });
        ev.preventDefault();
        return;
      }
      if (k === "Enter") {
        sendInput({
          type: "key",
          event_type: down ? "keyDown" : "keyUp",
          key: "Enter",
          code: "Enter",
          text: down ? "\r" : undefined,
          modifiers: 0,
        });
        ev.preventDefault();
        return;
      }
      if (k === "Backspace" || k === "Tab" || k === "Escape" || k.startsWith("Arrow")) {
        sendInput({ type: "key", event_type: down ? "keyDown" : "keyUp", key: k, code: ev.code, modifiers: 0 });
        ev.preventDefault();
      }
    };
    const onKeyDown = (ev: KeyboardEvent) => forwardRaw(ev, true);
    const onKeyUp = (ev: KeyboardEvent) => forwardRaw(ev, false);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
    };
  }, [controlling, sendInput]);

  // Domain-bound credential fill (v2.0.3): open loads vault METADATA
  // only; fill hands secretId (never a value) to the broker, which
  // types it into the live page natively.
  const openFill = async () => {
    const next = !fillOpen;
    setFillOpen(next);
    if (!next) return;
    try {
      const doc = await api.secrets();
      setSecrets((doc.secrets ?? []) as Array<Record<string, unknown>>);
    } catch (e) {
      toast(String(e));
    }
  };
  const doFill = async () => {
    if (!secretId) {
      toast("pick a vault secret first");
      return;
    }
    setFilling(true);
    try {
      await api.fillCredential(sessionId, secretId, selector || undefined);
      toast("credential filled into the live page (value never exposed)");
      setFillOpen(false);
      setSecretId("");
      setSelector("");
    } catch (e) {
      toast(String(e));
    } finally {
      setFilling(false);
    }
  };

  return (
    <div className="thin-scroll flex flex-1 flex-col overflow-y-auto px-3 py-3">
      <div className="mb-2 flex items-center gap-2">
        <button
          className={`rounded-lg px-2.5 py-1.5 text-[12px] font-medium ${
            controlling ? "bg-ink text-white" : "border border-hairline hover:bg-pill"
          }`}
          onClick={() => sendControl(controlling ? "release" : "take_control")}
        >
          {controlling ? "Return to agent" : "Take control"}
        </button>
        <a
          href={api.viewerLiveUrl(sessionId)}
          target="_blank"
          rel="noreferrer"
          className="flex items-center gap-1.5 rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] font-medium hover:bg-pill"
        >
          <SquareArrowOutUpRight size={12} /> Open native window
        </a>
        <div className="relative">
          <button
            className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-[12px] font-medium ${
              fillOpen ? "bg-ink text-white" : "border border-hairline hover:bg-pill"
            }`}
            onClick={() => void openFill()}
          >
            <KeyRound size={12} /> Fill credential
          </button>
          {fillOpen && (
            <div className="absolute right-0 top-9 z-10 w-80 rounded-xl border border-hairline bg-surface p-3 shadow-lg">
              <p className="mb-2 text-[11.5px] text-muted">
                The broker reads the secret from the local vault and types it into the
                live page natively — the value never reaches the UI, the agent or the
                network log.
              </p>
              <select
                aria-label="Credential"
                className="mb-2 w-full rounded-lg border border-hairline px-2 py-1.5 text-[12px]"
                value={secretId}
                onChange={(e) => setSecretId(e.target.value)}
              >
                <option value="">Pick a vault secret…</option>
                {secrets.map((s) => (
                  <option key={String(s.id)} value={String(s.id)}>
                    {String(s.name ?? s.id)} — {String(s.kind ?? "credential")} (bound:{" "}
                    {String(s.binding ?? "any domain")})
                  </option>
                ))}
              </select>
              <input
                aria-label="CSS selector"
                placeholder="CSS selector (optional)"
                className="mb-2 w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12px]"
                value={selector}
                onChange={(e) => setSelector(e.target.value)}
              />
              <button
                disabled={!secretId || filling}
                className="w-full rounded-lg bg-ink px-3 py-1.5 text-[12px] font-medium text-white hover:bg-black disabled:opacity-40"
                onClick={() => void doFill()}
              >
                {filling ? "Filling…" : "Fill now"}
              </button>
            </div>
          )}
        </div>
      </div>
      <div className="overflow-hidden rounded-xl border border-hairline">
        <canvas
          ref={canvasRef}
          width={960}
          height={600}
          tabIndex={0}
          className="block h-auto w-full cursor-default bg-surface focus:outline-none"
          onPointerDown={(e) => forward("mousePressed", e)}
          onPointerUp={(e) => forward("mouseReleased", e)}
          onPointerMove={(e) => forward("mouseMoved", e)}
          onWheel={(e) => forward("mouseMoved", e)}
          onKeyDown={(e) => forwardKey(e, true)}
          onKeyUp={(e) => forwardKey(e, false)}
        />
      </div>
      <p className="mt-2 text-[11.5px] text-muted">
        {controlling
          ? "You hold the lease — pointer, wheel and keys are forwarded."
          : "The agent holds the browser. Take control to interact."}
      </p>
    </div>
  );
}

// ------------------------------------------------------ Recording pane

function RecordingPane({
  sessionId,
  toast,
}: {
  sessionId: string;
  toast: (m: string) => void;
}) {
  const [entries, setEntries] = useState<Array<{ url: string; status?: number }>>([]);
  useEffect(() => {
    void api
      .recordingHar(sessionId)
      .then((har) => {
        setEntries(
          (har.log?.entries ?? []).map((e) => ({
            url: e.request?.url ?? "",
            status: e.response?.status,
          })),
        );
      })
      .catch(() => setEntries([]));
  }, [sessionId]);
  return (
    <div className="thin-scroll flex-1 overflow-y-auto px-3 py-3">
      <video
        controls
        className="mb-3 w-full rounded-xl border border-hairline bg-surface"
        src={api.recordingVideoUrl(sessionId)}
      />
      <div className="mb-1 flex items-center justify-between">
        <span className="text-[12px] font-medium">HAR ({entries.length} requests)</span>
        {/* M13-01 (D7): the .har download now goes through the
            authenticated fetch — the old string-replaced <a href> kept the
            ?key= param, but the gate accepted it ONLY on /video, so the
            .har link 401'd whenever LBAP_API_KEY was set. */}
        <button
          className="text-[12px] text-muted underline"
          onClick={() => {
            void api
              .downloadBlob(`/api/v4/recordings/${sessionId}/har`, `session-${sessionId}.har`)
              .catch((e) => toast(String(e)));
          }}
        >
          download .har
        </button>
      </div>
      <div className="overflow-hidden rounded-xl border border-hairline">
        <table className="w-full text-left text-[11.5px]">
          <thead className="bg-surface text-muted">
            <tr>
              <th className="px-2 py-1.5 font-medium">Status</th>
              <th className="px-2 py-1.5 font-medium">URL</th>
            </tr>
          </thead>
          <tbody>
            {entries.slice(0, 50).map((e, i) => (
              <tr key={i} className="border-t border-hairline">
                <td className="px-2 py-1 tabular-nums">{e.status ?? "—"}</td>
                <td className="max-w-0 truncate px-2 py-1 text-muted">{e.url}</td>
              </tr>
            ))}
            {entries.length === 0 && (
              <tr>
                <td className="px-2 py-2 text-muted" colSpan={2}>
                  No HAR recorded for this session yet.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
