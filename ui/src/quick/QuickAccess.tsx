/**
 * M11-03: the Quick Access modals — API key (one-click copy + rotate),
 * Agent Setup (copyable SDK / CLI / MCP snippets), and the built-in
 * Documentation reader. All local, all honest.
 */
import { useCallback, useEffect, useState } from "react";
import { Copy, RefreshCw, X } from "lucide-react";
import { api } from "../api";

function Shell({
  title,
  onClose,
  children,
  wide,
}: {
  title: string;
  onClose: () => void;
  children: React.ReactNode;
  wide?: boolean;
}) {
  return (
    <div
      className="fixed inset-0 z-40 grid place-items-center bg-black/25 p-4"
      role="dialog"
      aria-label={title}
      onClick={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        className={`flex max-h-[80vh] w-full ${wide ? "max-w-2xl" : "max-w-lg"} flex-col overflow-hidden rounded-2xl border border-hairline bg-white shadow-2xl`}
      >
        <div className="flex items-center justify-between border-b border-hairline px-5 py-3.5">
          <h2 className="text-[15px] font-semibold">{title}</h2>
          <button
            aria-label="Close"
            className="rounded-md p-1 text-muted hover:bg-pill hover:text-ink"
            onClick={onClose}
          >
            <X size={16} />
          </button>
        </div>
        <div className="thin-scroll overflow-y-auto px-5 py-4">{children}</div>
      </div>
    </div>
  );
}

function CopyRow({ label, value }: { label: string; value: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="mb-3">
      <div className="mb-1 text-[12px] font-medium text-muted">{label}</div>
      <div className="flex items-center gap-2 rounded-lg border border-hairline bg-surface px-3 py-2">
        <code className="thin-scroll min-w-0 flex-1 overflow-x-auto whitespace-pre text-[12px] text-ink">
          {value}
        </code>
        <button
          aria-label={`Copy ${label}`}
          className="shrink-0 rounded-md p-1.5 text-muted hover:bg-pill hover:text-ink"
          onClick={() => {
            void navigator.clipboard.writeText(value);
            setCopied(true);
            setTimeout(() => setCopied(false), 1200);
          }}
        >
          <Copy size={14} />
        </button>
        {copied && <span className="text-[11px] text-emerald-600">copied</span>}
      </div>
    </div>
  );
}

export function ApiKeyModal({
  onClose,
  toast,
}: {
  onClose: () => void;
  toast: (msg: string) => void;
}) {
  const [key, setKey] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      const doc = await api.localApiKey();
      setKey(doc.key);
      localStorage.setItem("lbap.apiKey", doc.key);
    } catch (e) {
      toast(String(e));
    }
  }, [toast]);

  useEffect(() => {
    void load();
  }, [load]);

  const rotate = async () => {
    setBusy(true);
    try {
      const doc = await api.rotateApiKey();
      setKey(doc.key);
      localStorage.setItem("lbap.apiKey", doc.key);
      toast("API key rotated");
    } catch (e) {
      toast(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Shell title="Local API Key" onClose={onClose}>
      <p className="mb-3 text-[13px] leading-relaxed text-muted">
        One shared key for everything running on this machine — SDK, CLI and
        MCP. It is stored locally, sent as the{" "}
        <code className="rounded bg-pill px-1">X-Browser-Use-API-Key</code>{" "}
        header, and can be rotated at any time. Nothing leaves this device.
      </p>
      <CopyRow label="Your key" value={key ?? "minting…"} />
      <div className="flex items-center gap-2">
        <button
          className="rounded-lg border border-hairline px-3 py-1.5 text-[12.5px] font-medium hover:bg-pill disabled:opacity-50"
          onClick={() => void rotate()}
          disabled={busy || !key}
        >
          <RefreshCw size={13} className="mr-1 inline" /> Rotate
        </button>
        <button
          className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black disabled:opacity-50"
          onClick={() => {
            if (key) void navigator.clipboard.writeText(key);
            toast("API key copied");
          }}
          disabled={!key}
        >
          Copy key
        </button>
      </div>
    </Shell>
  );
}

export function AgentSetupModal({ onClose }: { onClose: () => void }) {
  const origin = location.origin;
  const keyRef = "<your-local-api-key>";
  return (
    <Shell title="Agent Setup" onClose={onClose} wide>
      <p className="mb-4 text-[13px] leading-relaxed text-muted">
        Point any browser-use client at this machine. The agent runs entirely
        locally — your Chromium, your models, your files.
      </p>
      <CopyRow
        label="browser-use SDK (Python)"
        value={`from browser_use import Agent, Browser\n\nagent = Agent(\n    task="Open the fixture page and finish",\n    llm="openai/gpt-4.1-mini",  # or any local model\n    base_url="${origin}/api/v4",\n    api_key="${keyRef}",\n)\nawait agent.run()`}
      />
      <CopyRow
        label="lbap CLI"
        value={`# create a run\ncurl -X POST ${origin}/api/v4/runs \\\n  -H "X-Browser-Use-API-Key: ${keyRef}" \\\n  -H "Content-Type: application/json" \\\n  -d '{"task":"Open the fixture page and finish"}'\n\n# watch the timeline\ncurl ${origin}/api/v4/sessions/<session-id>/timeline \\\n  -H "X-Browser-Use-API-Key: ${keyRef}"`}
      />
      <CopyRow
        label="MCP server config"
        value={`{\n  "mcpServers": {\n    "lbap": {\n      "command": "lbap",\n      "args": ["mcp"],\n      "env": {\n        "LBAP_BASE_URL": "${origin}",\n        "LBAP_API_KEY": "${keyRef}"\n      }\n    }\n  }\n}`}
      />
    </Shell>
  );
}

export function DocsModal({ onClose }: { onClose: () => void }) {
  return (
    <Shell title="Documentation" onClose={onClose} wide>
      <div className="space-y-5 text-[13px] leading-relaxed text-ink/90">
        <section>
          <h3 className="mb-1 text-[14px] font-semibold">Local first, always</h3>
          <p className="text-muted">
            The control plane (Rust), the agent worker (Python browser-use),
            the Chromium instance, the model server and every recording live
            on this machine. There is no cloud component and no telemetry —
            check{" "}
            <code className="rounded bg-pill px-1">GET /api/v1/diagnostics</code>{" "}
            to verify it yourself.
          </p>
        </section>
        <section>
          <h3 className="mb-1 text-[14px] font-semibold">Sessions & runs</h3>
          <p className="text-muted">
            A <b>session</b> is a durable conversation with a workspace and
            (optionally) a live browser. A <b>run</b> is one agent turn inside
            it. The chat pane shows every turn's steps and verdict from the
            durable event log — the same rows the CLI reads.
          </p>
        </section>
        <section>
          <h3 className="mb-1 text-[14px] font-semibold">Files pane</h3>
          <p className="text-muted">
            Everything the agent writes (outputs/, MEMORY.md, uploads) is
            mirrored into the session workspace with exact sizes and SHA-256
            hashes. Download one file or the whole workspace as a ZIP.
          </p>
        </section>
        <section>
          <h3 className="mb-1 text-[14px] font-semibold">Browser pane</h3>
          <p className="text-muted">
            The canvas streams the agent's live Chromium over WebSocket.{" "}
            <b>Take control</b> borrows the pointer and keyboard; <b>Return
            to agent</b> hands it back. Recording & HAR capture every network
            request with secrets redacted.
          </p>
        </section>
        <section>
          <h3 className="mb-1 text-[14px] font-semibold">Providers</h3>
          <p className="text-muted">
            Configuration → Model Providers registers LM Studio, Unsloth
            Studio (with its vault-sealed Bearer), Ollama or any
            OpenAI/Anthropic-compatible endpoint. Test &amp; Qualify probes
            the endpoint live; the composer uses exactly the provider you
            pick — no restarts.
          </p>
        </section>
      </div>
    </Shell>
  );
}
