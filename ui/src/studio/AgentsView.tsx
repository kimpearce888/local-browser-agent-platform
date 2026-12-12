/**
 * M11-04: the conversational Agent Studio — the 3-pane view. Home mode
 * shows the centered composer; a live session shows header + chat
 * stream + floating composer + right inspector (Files / Browser /
 * Recording & HAR).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowUp,
  ChevronRight,
  CircleStop,
  Eye,
  EyeOff,
  Globe,
  Paperclip,
  PanelRightClose,
  PanelRightOpen,
  SquareArrowOutUpRight,
} from "lucide-react";
import ReactMarkdown from "react-markdown";
import { api, type ProviderRow, type Timeline, type TimelineTurn } from "../api";
import Inspector from "./Inspector";
import HomeComposer from "./HomeComposer";
import { DocsModal } from "../quick/QuickAccess";

export default function AgentsView({
  homeMode,
  sessionId,
  onSessionCreated,
  toast,
}: {
  homeMode?: boolean;
  sessionId: string | null;
  onSessionCreated: (id: string) => void;
  toast: (msg: string) => void;
}) {
  const [timeline, setTimeline] = useState<Timeline | null>(null);
  const [providers, setProviders] = useState<ProviderRow[]>([]);
  const [providerId, setProviderId] = useState<string>("");
  const [model, setModel] = useState<string>("");
  const [running, setRunning] = useState(false);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [inspectorTab, setInspectorTab] = useState<"files" | "browser" | "recording">(
    "browser",
  );
  const [browserVisible, setBrowserVisible] = useState(true);
  // M11 audit: a session created by the FIRST paperclip attach from Home
  // (uploads need a workspace; the run then binds to this session).
  const [draftSessionId, setDraftSessionId] = useState<string | null>(null);
  // M13-04 (D13): the REAL session cost from the durable usage ledger.
  const [costBadge, setCostBadge] = useState<string | null>(null);
  // M13-04 (D16): pending approvals + human-handoff for inline chat cards.
  const [pendingApprovals, setPendingApprovals] = useState<
    Array<Record<string, unknown>>
  >([]);
  const [awaitingHuman, setAwaitingHuman] = useState(false);
  // M13-04 (D15): the header Help button opens the REAL Docs modal.
  const [docsOpen, setDocsOpen] = useState(false);

  useEffect(() => {
    void api
      .providers()
      .then((doc) => {
        setProviders(doc.providers);
        if (doc.providers.length && !providerId) {
          setProviderId(doc.providers[0].id);
          setModel(doc.providers[0].models[0] ?? "");
        }
      })
      .catch(() => setProviders([]));
  }, []);

  const refresh = useCallback(async () => {
    if (!sessionId) return;
    try {
      const tl = await api.timeline(sessionId);
      setTimeline(tl);
      const live = tl.turns.some((t) => t.status === "running" || t.status === "queued");
      setRunning(live);
      // M13-04 (D16): a human-handoff pauses the session — surface the
      // takeover card inside the chat stream.
      setAwaitingHuman(tl.turns.some((t) => t.status === "awaiting_human"));
      // M13-04 (D16): poll pending approvals for the newest run so the
      // Approve/Deny cards render inline.
      const latestRun = tl.turns.at(-1)?.runId;
      if (latestRun) {
        try {
          const doc = await api.approvalsForRun(latestRun);
          const pending = (doc.approvals ?? []).filter(
            (a) => String((a as Record<string, unknown>).status ?? "pending") === "pending",
          );
          setPendingApprovals(pending as Array<Record<string, unknown>>);
        } catch {
          setPendingApprovals([]);
        }
      }
    } catch {
      /* session may not exist yet */
    }
    // M13-04 (D13): the real cost badge (hardcoded "$0.000 local" is gone).
    try {
      const cost = await api.sessionCost(sessionId);
      const usd = cost.totalCostUsd ?? "$0.0000";
      const tok = (cost.inputTokens ?? 0) + (cost.outputTokens ?? 0);
      setCostBadge(`${usd}${tok > 0 ? ` · ${tok.toLocaleString()} tok` : " · local"}`);
    } catch {
      setCostBadge(null);
    }
  }, [sessionId]);

  useEffect(() => {
    if (!sessionId) return;
    void refresh();
    const timer = setInterval(() => void refresh(), 2000);
    return () => clearInterval(timer);
  }, [sessionId, refresh]);

  // M13-04 (D10): the composer's Vision / Judge toggles ride the run.
  const launch = useCallback(
    async (
      task: string,
      opts?: { useVision?: boolean; independentJudge?: boolean },
    ) => {
      if (!task.trim()) return;
      try {
        // The on-the-fly session path (create_run binds the session) —
        // the drive launches its own managed browser for the session.
        // A draft session (paperclip attach from Home) is reused so the
        // uploaded files already live in THIS session's workspace.
        const created = await api.createRun({
          task,
          sessionId: sessionId || draftSessionId || undefined,
          model: model || undefined,
          providerId: providerId || undefined,
          useVision: opts?.useVision,
          independentJudge: opts?.independentJudge,
        });
        const sid = created.sessionId || sessionId;
        if (!sid) throw new Error("run accepted without a sessionId");
        onSessionCreated(sid);
        toast(`Run ${created.id.slice(0, 13)}… accepted`);
        setRunning(true);
        void refresh();
      } catch (e) {
        toast(String(e));
      }
    },
    [sessionId, draftSessionId, model, providerId, onSessionCreated, toast, refresh],
  );

  // M11 audit: REAL paperclip attach — resolve (or create) the session
  // workspace and upload the file into it BEFORE any run exists. From
  // Home the first attach creates the draft session; the run then binds
  // to it, so the Files pane lists the upload alongside run outputs.
  const attachFiles = useCallback(
    async (file: File) => {
      try {
        let sid = sessionId || draftSessionId;
        if (!sid) {
          const created = await api.createSession("Draft — attachments pending");
          sid = created.id;
          setDraftSessionId(sid);
          onSessionCreated(sid);
          toast(`Session ${sid.slice(0, 13)}… created for attachments`);
        }
        const tl = timeline?.workspaceId
          ? { workspaceId: timeline.workspaceId }
          : await api.sessionWorkspace(sid);
        await api.uploadFile(tl.workspaceId, file);
        toast(`Attached ${file.name} to the session workspace`);
        void refresh();
      } catch (e) {
        toast(String(e));
      }
    },
    [sessionId, draftSessionId, timeline, onSessionCreated, toast, refresh],
  );

  if (homeMode || !sessionId) {
    return (
      <HomeComposer
        providers={providers}
        providerId={providerId}
        model={model}
        onProviderChange={(pid, m) => {
          setProviderId(pid);
          setModel(m);
        }}
        onAttach={attachFiles}
        onLaunch={launch}
      />
    );
  }

  const durableTitle = timeline?.title || timeline?.task || "Session";

  return (
    <div className="flex h-full flex-col">
      {/* ---- Header ---- */}
      <header className="flex items-center gap-2 border-b border-hairline px-4 py-2.5">
        <TitleEditor
          sessionId={sessionId}
          durableTitle={durableTitle}
          onSaved={() => void refresh()}
          toast={toast}
        />
        <button
          className="rounded-md px-2.5 py-1.5 text-[12.5px] text-muted hover:bg-pill hover:text-ink"
          onClick={() => setDocsOpen(true)}
        >
          Help
        </button>
        {docsOpen && <DocsModal onClose={() => setDocsOpen(false)} />}
        <ShareButton sessionId={sessionId} toast={toast} />
        <button
          className={`flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[12.5px] ${
            browserVisible ? "text-ink" : "text-muted"
          } hover:bg-pill`}
          onClick={() => {
            setBrowserVisible((v) => !v);
            if (!browserVisible) setInspectorTab("browser");
          }}
        >
          <Globe size={14} />
          Browser
          {timeline?.browserSessionId && (
            <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" aria-label="live" />
          )}
        </button>
        <button
          className={`flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[12.5px] ${
            inspectorOpen ? "text-ink" : "text-muted"
          } hover:bg-pill`}
          onClick={() => setInspectorOpen((v) => !v)}
        >
          {inspectorOpen ? <PanelRightClose size={14} /> : <PanelRightOpen size={14} />}
          Files
        </button>
      </header>

      <div className="flex min-h-0 flex-1">
        {/* ---- Center chat stream ---- */}
        <div className="thin-scroll flex min-w-0 flex-1 flex-col overflow-y-auto">
          <ChatStream
            turns={timeline?.turns ?? []}
            running={running}
            approvals={pendingApprovals}
            awaitingHuman={awaitingHuman}
            sessionId={sessionId}
            onDecide={async (id, grant) => {
              try {
                await api.decideApproval(id, grant);
                toast(grant ? "approved" : "denied");
                void refresh();
              } catch (e) {
                toast(String(e));
              }
            }}
            onTakeover={() => {
              setBrowserVisible(true);
              setInspectorTab("browser");
              setInspectorOpen(true);
            }}
          />
        </div>

        {/* ---- Right inspector ---- */}
        {inspectorOpen && (
          <Inspector
            sessionId={sessionId}
            workspaceId={timeline?.workspaceId ?? null}
            browserVisible={browserVisible && inspectorTab === "browser"}
            tab={inspectorTab}
            setTab={setInspectorTab}
            toast={toast}
          />
        )}
      </div>

      {/* ---- Floating bottom composer ---- */}
      <div className="border-t border-hairline px-4 py-3">
        <Composer
          running={running}
          providers={providers}
          providerId={providerId}
          setProviderId={setProviderId}
          model={model}
          setModel={setModel}
          timeline={timeline}
          costBadge={costBadge}
          onSend={launch}
          onAttach={attachFiles}
          toast={toast}
        />
      </div>
    </div>
  );
}

/// M13-04 (D14): the editable session title — saves on blur/Enter via
/// the real `PATCH /api/v4/sessions/{id}` (the old input was a readOnly
/// no-op "editable in a later pass").
function TitleEditor({
  sessionId,
  durableTitle,
  onSaved,
  toast,
}: {
  sessionId: string;
  durableTitle: string;
  onSaved: () => void;
  toast: (m: string) => void;
}) {
  const [value, setValue] = useState(durableTitle);
  const [editing, setEditing] = useState(false);
  useEffect(() => {
    if (!editing) setValue(durableTitle);
  }, [durableTitle, editing]);
  const save = async () => {
    setEditing(false);
    const next = value.trim();
    if (!next || next === durableTitle) return;
    try {
      await api.renameSession(sessionId, next);
      onSaved();
      toast("title saved");
    } catch (e) {
      toast(String(e));
    }
  };
  return (
    <input
      className="min-w-0 flex-1 truncate rounded-md border border-transparent px-1.5 py-1 text-[14px] font-medium hover:border-hairline focus:border-hairline focus:outline-none"
      value={value}
      aria-label="Session title"
      onChange={(e) => {
        setValue(e.target.value);
        setEditing(true);
      }}
      onBlur={() => void save()}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          void save();
        }
        if (e.key === "Escape") {
          setValue(durableTitle);
          setEditing(false);
        }
      }}
    />
  );
}

function ShareButton({
  sessionId,
  toast,
}: {
  sessionId: string;
  toast: (m: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [url, setUrl] = useState<string | null>(null);
  return (
    <div className="relative">
      <button
        className="rounded-md px-2.5 py-1.5 text-[12.5px] text-muted hover:bg-pill hover:text-ink"
        onClick={async () => {
          try {
            const doc = await api.shareSession(sessionId);
            setUrl(doc.shareUrl ?? null);
            setOpen(true);
          } catch (e) {
            toast(String(e));
          }
        }}
      >
        Share
      </button>
      {open && (
        <div className="absolute right-0 top-full z-20 mt-1 w-72 rounded-xl border border-hairline bg-white p-3 shadow-lg">
          <div className="mb-2 text-[12px] font-medium">Read-only share link</div>
          {url ? (
            <CopyMini value={url} onCopied={() => toast("Share link copied")} />
          ) : (
            <div className="text-[12px] text-muted">No share link yet — create one?</div>
          )}
          <div className="mt-2 flex gap-2">
            {!url && (
              <button
                className="rounded-lg bg-ink px-2.5 py-1.5 text-[12px] font-medium text-white"
                onClick={async () => {
                  try {
                    const doc = await api.shareSession(sessionId);
                    setUrl(doc.shareUrl ?? null);
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                Create link
              </button>
            )}
            {url && (
              <button
                className="rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] font-medium hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.revokeSession(sessionId);
                    setUrl(null);
                    toast("Share link revoked");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                Revoke
              </button>
            )}
            <button
              className="ml-auto rounded-lg px-2.5 py-1.5 text-[12px] text-muted hover:bg-pill"
              onClick={() => setOpen(false)}
            >
              Close
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function CopyMini({ value, onCopied }: { value: string; onCopied: () => void }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="flex items-center gap-1.5 rounded-lg border border-hairline bg-surface px-2 py-1.5">
      <code className="min-w-0 flex-1 truncate text-[11.5px]">{value}</code>
      <button
        aria-label="Copy share link"
        className="rounded p-1 text-muted hover:text-ink"
        onClick={() => {
          void navigator.clipboard.writeText(value);
          setCopied(true);
          onCopied();
          setTimeout(() => setCopied(false), 1200);
        }}
      >
        <SquareArrowOutUpRight size={12} />
      </button>
      {copied && <span className="text-[11px] text-emerald-600">copied</span>}
    </div>
  );
}

function ChatStream({
  turns,
  running,
  approvals,
  awaitingHuman,
  sessionId,
  onDecide,
  onTakeover,
}: {
  turns: TimelineTurn[];
  running: boolean;
  // M13-04 (D16): pending approval rows for the active run.
  approvals?: Array<Record<string, unknown>>;
  awaitingHuman?: boolean;
  sessionId?: string;
  onDecide?: (approvalId: string, grant: boolean) => void | Promise<void>;
  onTakeover?: () => void;
}) {
  if (turns.length === 0 && !running) {
    return (
      <div className="flex flex-1 items-center justify-center px-6 py-16">
        <p className="text-center text-[13px] text-muted">
          Nothing yet — send the first prompt below. Steps, files and the
          verdict appear here as the agent works.
        </p>
      </div>
    );
  }
  return (
    <div className="mx-auto w-full max-w-3xl space-y-6 px-6 py-6">
      {/* M13-04 (D16): inline APPROVAL cards — digest-locked gates the
          operator can grant/deny without leaving the chat. */}
      {(approvals ?? []).length > 0 && (
        <div className="space-y-2">
          {(approvals ?? []).map((a) => (
            <div
              key={String(a.id)}
              className="rounded-2xl border border-amber-300 bg-amber-50 px-4 py-3"
            >
              <div className="flex items-center gap-2">
                <span className="text-[13px] font-semibold text-amber-900">
                  Approval required
                </span>
                <span className="rounded-full bg-amber-100 px-2 py-0.5 text-[11px] text-amber-800">
                  {String(a.actionKind ?? a.action_kind ?? "action")}
                </span>
              </div>
              <div className="mt-1 break-all font-mono text-[11px] text-amber-800">
                digest {String(a.actionDigest ?? a.action_digest ?? "")}
              </div>
              <div className="mt-2 flex gap-2">
                <button
                  className="rounded-lg bg-emerald-600 px-3 py-1.5 text-[12px] font-medium text-white hover:bg-emerald-700"
                  onClick={() => void onDecide?.(String(a.id), true)}
                >
                  Approve
                </button>
                <button
                  className="rounded-lg border border-red-200 bg-white px-3 py-1.5 text-[12px] font-medium text-red-700 hover:bg-red-50"
                  onClick={() => void onDecide?.(String(a.id), false)}
                >
                  Deny
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
      {/* M13-04 (D16): human-handoff card — a paused run hands the
          browser to the operator. */}
      {awaitingHuman && sessionId && (
        <div className="rounded-2xl border border-sky-300 bg-sky-50 px-4 py-3">
          <div className="text-[13px] font-semibold text-sky-900">
            Human decision requested
          </div>
          <div className="mt-1 text-[12px] text-sky-800">
            The agent paused and handed the live browser to you.
          </div>
          <button
            className="mt-2 rounded-lg bg-sky-600 px-3 py-1.5 text-[12px] font-medium text-white hover:bg-sky-700"
            onClick={() => onTakeover?.()}
          >
            Switch to Browser Takeover
          </button>
        </div>
      )}
      {turns.map((turn, i) => (
        <TurnBlock key={turn.runId || i} turn={turn} />
      ))}
      {running && (
        <div className="flex items-center gap-2 text-[13px] text-muted">
          <span className="pulse-dot h-2 w-2 rounded-full bg-emerald-500" />
          Working…
        </div>
      )}
    </div>
  );
}

function TurnBlock({ turn }: { turn: TimelineTurn }) {
  const [expanded, setExpanded] = useState(false);
  const worked = turn.workedSeconds ?? 0;
  const live = ["running", "queued", "created", "pending", "dispatching"].includes(
    turn.status,
  );
  const steps = turn.steps ?? [];
  return (
    <div>
      <div className="flex justify-end">
        <div className="max-w-[85%] rounded-2xl bg-pill px-4 py-2.5 text-[13.5px] leading-relaxed">
          {turn.prompt}
        </div>
      </div>
      <div className="mt-3">
        <button
          className="flex items-center gap-1 text-[12.5px] text-muted hover:text-ink"
          onClick={() => setExpanded((e) => !e)}
        >
          {live ? (
            <>
              <span className="pulse-dot h-2 w-2 rounded-full bg-emerald-500" />
              Working…
            </>
          ) : (
            <>Worked for {worked}s</>
          )}
          <ChevronRight
            size={13}
            className={`transition-transform ${expanded ? "rotate-90" : ""}`}
          />
        </button>
        {expanded && (
          <div className="mt-2 space-y-1.5 rounded-xl border border-hairline bg-surface px-4 py-3 text-[12.5px]">
            {steps.length === 0 && (
              <div className="text-muted">
                No step events recorded for this turn.
              </div>
            )}
            {steps.map((s, i) => (
              <div key={i} className="flex items-start gap-2">
                <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-hairline" />
                <div>
                  <span className="font-medium">{s.label}</span>
                  {s.detail != null && (
                    <span className="text-muted"> — {String(s.detail)}</span>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
        {turn.result && (
          <div className="prose prose-sm mt-2 max-w-none text-[13.5px] leading-relaxed">
            <ReactMarkdown>{turn.result}</ReactMarkdown>
          </div>
        )}
        {turn.judge != null && (
          <div className="mt-2 inline-flex items-center gap-1.5 rounded-full bg-pill px-2.5 py-1 text-[11.5px] text-muted">
            judge: {JSON.stringify(turn.judge).slice(0, 80)}
          </div>
        )}
      </div>
    </div>
  );
}

function Composer({
  running,
  providers,
  providerId,
  setProviderId,
  model,
  setModel,
  timeline,
  costBadge,
  onSend,
  onAttach,
  toast,
}: {
  running: boolean;
  providers: ProviderRow[];
  providerId: string;
  setProviderId: (v: string) => void;
  model: string;
  setModel: (v: string) => void;
  timeline: Timeline | null;
  // M13-04 (D13): the REAL session cost from the usage ledger.
  costBadge?: string | null;
  onSend: (task: string, opts?: { useVision?: boolean; independentJudge?: boolean }) => void;
  onAttach: (file: File) => void | Promise<void>;
  toast: (m: string) => void;
}) {
  const [text, setText] = useState("");
  const [providerOpen, setProviderOpen] = useState(false);
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [visionOnly, setVisionOnly] = useState(false);
  const [judge, setJudge] = useState(true);
  const areaRef = useRef<HTMLTextAreaElement>(null);
  const attachRef = useRef<HTMLInputElement>(null);
  const provider = providers.find((p) => p.id === providerId);

  const send = () => {
    const task = text.trim();
    if (!task || running) return;
    setText("");
    // M13-04 (D10): the toggles are REAL now — they ride POST /api/v4/runs
    // into the worker (LBAP_USE_VISION / LBAP_INDEPENDENT_JUDGE).
    onSend(task, { useVision: visionOnly, independentJudge: judge });
  };

  return (
    <div className="mx-auto max-w-3xl rounded-2xl border border-hairline shadow-sm">
      <textarea
        ref={areaRef}
        rows={1}
        aria-label="Message the agent"
        placeholder="Message the agent…"
        className="thin-scroll block max-h-40 w-full resize-none rounded-t-2xl bg-transparent px-4 py-3 text-[13.5px] outline-none placeholder:text-muted"
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          const el = areaRef.current;
          if (el) {
            el.style.height = "auto";
            el.style.height = `${Math.min(el.scrollHeight, 160)}px`;
          }
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            send();
          }
        }}
      />
      <div className="flex items-center gap-1.5 px-3 pb-2.5 pt-1 text-[12.5px]">
        <button
          aria-label="Attach file"
          className="rounded-md p-1.5 text-muted hover:bg-pill hover:text-ink"
          onClick={() => attachRef.current?.click()}
        >
          <Paperclip size={15} />
        </button>
        <input
          ref={attachRef}
          type="file"
          className="hidden"
          onChange={(e) => {
            const f = e.target.files?.[0];
            e.target.value = "";
            if (f) void onAttach(f);
          }}
        />
        <div className="relative">
          <button
            className="flex items-center gap-1.5 rounded-lg px-2 py-1.5 hover:bg-pill"
            onClick={() => {
              setProviderOpen((v) => !v);
              setOptionsOpen(false);
            }}
          >
            <Globe size={13} className="text-muted" />
            <span className="font-medium">{model || provider?.name || "model"}</span>
            <ChevronRight size={12} className={`rotate-90 ${providerOpen ? "rotate-[270deg]" : ""}`} />
          </button>
          {providerOpen && (
            <div className="absolute bottom-full left-0 z-20 mb-1 w-72 rounded-xl border border-hairline bg-white p-2 shadow-lg">
              {providers.length === 0 && (
                <div className="px-2 py-1.5 text-[12px] text-muted">
                  No providers registered — add one in Configuration → Model Providers.
                </div>
              )}
              {providers.map((p) => (
                <div key={p.id} className="mb-1">
                  <div className="flex items-center justify-between rounded-lg px-2 py-1.5 text-[12px] font-medium hover:bg-pill">
                    <span>{p.name}</span>
                    {p.qualifiedAt && <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />}
                  </div>
                  <div className="flex flex-wrap gap-1 px-2 pb-1">
                    {p.models.map((m) => (
                      <button
                        key={m}
                        className={`rounded-full px-2 py-0.5 text-[11.5px] ${
                          m === model && p.id === providerId
                            ? "bg-pill font-medium"
                            : "border border-hairline hover:bg-pill"
                        }`}
                        onClick={() => {
                          setProviderId(p.id);
                          setModel(m);
                          setProviderOpen(false);
                        }}
                      >
                        {m}
                      </button>
                    ))}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
        <div className="relative">
          <button
            className="flex items-center gap-1 rounded-lg px-2 py-1.5 hover:bg-pill"
            onClick={() => {
              setOptionsOpen((v) => !v);
              setProviderOpen(false);
            }}
          >
            {visionOnly || judge ? "On" : "Off"}
            <ChevronRight size={12} className={`rotate-90 ${optionsOpen ? "rotate-[270deg]" : ""}`} />
          </button>
          {optionsOpen && (
            <div className="absolute bottom-full left-0 z-20 mb-1 w-60 rounded-xl border border-hairline bg-white p-2 text-[12.5px] shadow-lg">
              <ToggleRow
                label="Vision frames"
                on={visionOnly}
                onChange={setVisionOnly}
              />
              <ToggleRow label="Independent judge" on={judge} onChange={setJudge} />
            </div>
          )}
        </div>
        {/* M13-04 (D13): the real session cost — polled from the durable
            usage ledger, not a hardcoded string. */}
        <span className="ml-auto rounded-full bg-pill px-2 py-0.5 text-[11.5px] tabular-nums text-muted">
          {costBadge ?? "local"}
        </span>
        <button
          aria-label={running ? "Stop" : "Send"}
          className={`grid h-8 w-8 place-items-center rounded-full ${
            running ? "bg-pill text-ink hover:bg-hairline" : "bg-ink text-white hover:bg-black"
          }`}
          onClick={() => {
            if (running) {
              const runId = timeline?.turns.at(-1)?.runId;
              if (runId)
                void api.cancelRun(runId).catch((e) => toast(String(e)));
              return;
            }
            send();
          }}
        >
          {running ? <CircleStop size={15} /> : <ArrowUp size={15} />}
        </button>
      </div>
    </div>
  );
}

function ToggleRow({
  label,
  on,
  onChange,
}: {
  label: string;
  on: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <button
      className="flex w-full items-center justify-between rounded-lg px-2 py-1.5 hover:bg-pill"
      onClick={() => onChange(!on)}
    >
      <span>{label}</span>
      {on ? <Eye size={14} className="text-emerald-600" /> : <EyeOff size={14} className="text-muted" />}
    </button>
  );
}

export { CopyMini, ChatStream, Composer, TurnBlock };
