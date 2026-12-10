/**
 * M11-05: Configuration — the tabbed settings hub. Model Providers
 * (one-click cards + real Test & Qualify), Profiles, Proxies & Stealth,
 * Extensions, Workflows & Schedules, Teams, Integrations & Webhooks,
 * Approvals & Secrets, Diagnostics.
 */
import { useCallback, useEffect, useState } from "react";
import { PlayCircle, Plus, Trash2 } from "lucide-react";
import { api, type ProviderRow } from "../api";

const TABS = [
  "Model Providers",
  "Browser Profiles",
  "Proxies & Stealth",
  "Extensions",
  "Workflows & Schedules",
  "Teams",
  "Integrations & Webhooks",
  "Approvals & Secrets",
  "Diagnostics",
] as const;

type Tab = (typeof TABS)[number];

export default function ConfigurationView({
  toast,
}: {
  toast: (m: string) => void;
}) {
  const [tab, setTab] = useState<Tab>("Model Providers");
  return (
    <div className="flex h-full">
      <nav className="w-56 shrink-0 border-r border-hairline bg-surface px-2 py-3 text-[13px]">
        {TABS.map((t) => (
          <button
            key={t}
            className={`flex w-full items-center rounded-lg px-3 py-2 text-left ${
              tab === t ? "bg-pill font-medium text-ink" : "text-ink/80 hover:bg-pill/70"
            }`}
            onClick={() => setTab(t)}
          >
            {t}
          </button>
        ))}
      </nav>
      <div className="thin-scroll min-w-0 flex-1 overflow-y-auto px-6 py-6">
        {tab === "Model Providers" && <ProvidersTab toast={toast} />}
        {tab === "Diagnostics" && <DiagnosticsTab />}
        {!["Model Providers", "Diagnostics"].includes(tab) && (
          <PlaceholderTab tab={tab} />
        )}
      </div>
    </div>
  );
}

function ProvidersTab({ toast }: { toast: (m: string) => void }) {
  const [rows, setRows] = useState<ProviderRow[]>([]);
  const load = useCallback(async () => {
    try {
      setRows((await api.providers()).providers);
    } catch {
      setRows([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  const kinds = ["lm_studio", "unsloth", "ollama", "custom"] as const;
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Model Providers</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        Register local or BYOK sources. Test &amp; Qualify probes the endpoint
        live; qualified providers feed the composer's model dropdown.
      </p>
      <div className="mb-5 grid grid-cols-1 gap-3 md:grid-cols-2">
        {rows.map((p) => (
          <div key={p.id} className="rounded-2xl border border-hairline p-4">
            <div className="mb-1 flex items-center gap-2">
              <span className="text-[13.5px] font-semibold">{p.name}</span>
              <span className="rounded-full bg-pill px-2 py-0.5 text-[11px] text-muted">{p.kind}</span>
              <span
                className={`ml-auto h-2 w-2 rounded-full ${
                  p.qualification?.reachable ? "bg-emerald-500" : "bg-hairline"
                }`}
                title={p.qualification?.reachable ? "qualified" : p.qualification?.error ?? "not qualified"}
              />
            </div>
            <div className="mb-2 truncate text-[11.5px] text-muted">{p.baseUrl || "—"}</div>
            <div className="mb-3 flex flex-wrap gap-1">
              {(p.models ?? []).map((m) => (
                <span key={m} className="rounded-full bg-pill px-2 py-0.5 text-[11px]">
                  {m}
                </span>
              ))}
            </div>
            <div className="flex gap-2 text-[12px]">
              <button
                className="flex items-center gap-1 rounded-lg border border-hairline px-2.5 py-1.5 font-medium hover:bg-pill"
                onClick={async () => {
                  try {
                    const after = await api.qualifyProvider(p.id);
                    toast(
                      after.qualification?.reachable
                        ? `qualified — ${after.models.length} models`
                        : `honest failure: ${after.qualification?.error ?? "unreachable"}`,
                    );
                    void load();
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <PlayCircle size={12} /> Test & Qualify
              </button>
              <button
                className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.deleteProvider(p.id);
                    void load();
                    toast("provider removed");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </div>
        ))}
        {rows.length === 0 && (
          <div className="col-span-full rounded-2xl border border-dashed border-hairline px-6 py-8 text-center text-[13px] text-muted">
            No providers yet — add LM Studio, Unsloth Studio, Ollama or a custom endpoint.
          </div>
        )}
      </div>
      <AddProviderRow kinds={kinds} onDone={load} toast={toast} />
    </div>
  );
}

function AddProviderRow({
  kinds,
  onDone,
  toast,
}: {
  kinds: readonly string[];
  onDone: () => void;
  toast: (m: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [kind, setKind] = useState<string>(kinds[0]);
  const [name, setName] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [dialect, setDialect] = useState("openai");
  const [vaultSecret, setVaultSecret] = useState("");
  if (!open) {
    return (
      <button
        className="flex items-center gap-1.5 rounded-xl border border-dashed border-hairline px-4 py-2.5 text-[13px] font-medium text-muted hover:bg-pill hover:text-ink"
        onClick={() => setOpen(true)}
      >
        <Plus size={14} /> Add provider
      </button>
    );
  }
  return (
    <div className="max-w-xl space-y-2 rounded-2xl border border-hairline p-4">
      <div className="flex gap-2">
        <select
          aria-label="Provider kind"
          className="rounded-lg border border-hairline px-2 py-1.5 text-[12.5px]"
          value={kind}
          onChange={(e) => setKind(e.target.value)}
        >
          {kinds.map((k) => (
            <option key={k}>{k}</option>
          ))}
        </select>
        <input
          aria-label="Provider name"
          placeholder="Name"
          className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      </div>
      <input
        aria-label="Base URL"
        placeholder="Base URL (e.g. http://127.0.0.1:1234)"
        className="w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
        value={baseUrl}
        onChange={(e) => setBaseUrl(e.target.value)}
      />
      <div className="flex gap-2">
        <select
          aria-label="Dialect"
          className="rounded-lg border border-hairline px-2 py-1.5 text-[12.5px]"
          value={dialect}
          onChange={(e) => setDialect(e.target.value)}
        >
          <option>openai</option>
          <option>anthropic</option>
        </select>
        <input
          aria-label="Vault secret name"
          placeholder="Vault secret name (BYOK, optional)"
          className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={vaultSecret}
          onChange={(e) => setVaultSecret(e.target.value)}
        />
      </div>
      <div className="flex gap-2">
        <button
          className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black"
          onClick={async () => {
            const id = name.trim().toLowerCase().replace(/\s+/g, "-") || `provider-${Date.now()}`;
            try {
              await api.saveProvider({
                id,
                name: name || id,
                kind,
                baseUrl,
                dialect,
                vaultSecret: vaultSecret || undefined,
              });
              toast("provider saved — run Test & Qualify");
              setOpen(false);
              onDone();
            } catch (e) {
              toast(String(e));
            }
          }}
        >
          Save provider
        </button>
        <button
          className="rounded-lg px-3 py-1.5 text-[12.5px] text-muted hover:bg-pill"
          onClick={() => setOpen(false)}
        >
          Cancel
        </button>
      </div>
    </div>
  );
}

function DiagnosticsTab() {
  const [doc, setDoc] = useState<Record<string, unknown> | null>(null);
  useEffect(() => {
    void api.diagnostics().then(setDoc).catch(() => setDoc(null));
  }, []);
  return (
    <div>
      <h1 className="mb-3 text-[18px] font-semibold">Diagnostics</h1>
      <pre className="thin-scroll max-h-[60vh] overflow-auto rounded-2xl border border-hairline bg-surface px-4 py-3 text-[12px] leading-relaxed">
        {doc ? JSON.stringify(doc, null, 2) : "loading…"}
      </pre>
      <p className="mt-3 text-[12.5px] text-muted">
        Zero-telemetry status: the deny list blocks every known analytics
        endpoint; nothing leaves this machine.
      </p>
    </div>
  );
}

function PlaceholderTab({ tab }: { tab: string }) {
  return (
    <div>
      <h1 className="mb-2 text-[18px] font-semibold">{tab}</h1>
      <p className="max-w-xl text-[13px] leading-relaxed text-muted">
        The {tab} surface is served by the same durable API rows the CLI uses
        (profiles, proxies, extensions, workflows, schedules, teams,
        integrations, webhooks, approvals, vault). This Studio tab binds the
        matching endpoints in the next pass — everything remains local and
        verifiable through <code className="rounded bg-pill px-1">/api/v1/*</code>{" "}
        meanwhile.
      </p>
    </div>
  );
}
