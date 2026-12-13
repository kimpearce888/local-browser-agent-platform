/**
 * M11-05: Configuration — the tabbed settings hub. M13-04 (D9): every
 * tab binds the matching durable API surface — the PlaceholderTab is
 * GONE. Model Providers (cards + real Test & Qualify + capability
 * badges), Browser Profiles, Proxies & Stealth, Extensions, Workflows &
 * Schedules, Teams, Integrations & Webhooks, Approvals & Secrets,
 * Diagnostics.
 */
import { useCallback, useEffect, useState } from "react";
import { PlayCircle, Plus, RefreshCw, Trash2, Upload } from "lucide-react";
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
        {tab === "Browser Profiles" && <ProfilesTab toast={toast} />}
        {tab === "Proxies & Stealth" && <ProxiesTab toast={toast} />}
        {tab === "Extensions" && <ExtensionsTab toast={toast} />}
        {tab === "Workflows & Schedules" && <WorkflowsSchedulesTab toast={toast} />}
        {tab === "Teams" && <TeamsTab toast={toast} />}
        {tab === "Integrations & Webhooks" && <IntegrationsWebhooksTab toast={toast} />}
        {tab === "Approvals & Secrets" && <ApprovalsSecretsTab toast={toast} />}
        {tab === "Diagnostics" && <DiagnosticsTab />}
      </div>
    </div>
  );
}

// ------------------------------------------------------------ shared bits

function EmptyHint({ children }: { children: React.ReactNode }) {
  return (
    <div className="rounded-2xl border border-dashed border-hairline px-6 py-8 text-center text-[13px] text-muted">
      {children}
    </div>
  );
}

function RowCard({ children }: { children: React.ReactNode }) {
  return (
    <div className="rounded-2xl border border-hairline p-4">{children}</div>
  );
}

function Pill({ children }: { children: React.ReactNode }) {
  return (
    <span className="rounded-full bg-pill px-2 py-0.5 text-[11px] text-muted">
      {children}
    </span>
  );
}

// ------------------------------------------------------- Model Providers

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
        live — and when the worker env is available it runs the FULL
        capability suite (chat, tool calling, Python REPL, vision, structured
        output, context) whose badges render below.
      </p>
      <div className="mb-5 grid grid-cols-1 gap-3 md:grid-cols-2">
        {rows.map((p) => {
          const qual = p.qualification as Record<string, unknown> | undefined;
          const caps = qual?.capabilities as Record<string, unknown> | undefined;
          const suite = qual?.capabilitySuite === true;
          return (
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
              <div className="mb-2 flex flex-wrap gap-1">
                {(p.models ?? []).map((m) => (
                  <span key={m} className="rounded-full bg-pill px-2 py-0.5 text-[11px]">
                    {m}
                  </span>
                ))}
              </div>
              {/* M13-04 (D19): the persisted capability matrix badges. */}
              {suite && caps && (
                <div className="mb-3 flex flex-wrap gap-1">
                  {Object.entries(caps)
                    .filter(([k]) => !["model", "base_url"].includes(k))
                    .map(([k, v]) => (
                      <span
                        key={k}
                        className={`rounded-full px-2 py-0.5 text-[10.5px] ${
                          v === true
                            ? "bg-emerald-50 text-emerald-700"
                            : v === false
                              ? "bg-red-50 text-red-700"
                              : "bg-pill text-muted"
                        }`}
                        title={`${k}: ${JSON.stringify(v)}`}
                      >
                        {k}
                      </span>
                    ))}
                </div>
              )}
              {suite && (
                <div className="mb-3 text-[11px] text-muted">
                  capability suite:{" "}
                  {typeof caps?.tokens_per_sec === "number"
                    ? `${caps.tokens_per_sec} tok/s · `
                    : ""}
                  {typeof caps?.context_window_tokens === "number"
                    ? `${caps.context_window_tokens} ctx`
                    : "full matrix"}
                </div>
              )}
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
          );
        })}
        {rows.length === 0 && (
          <div className="col-span-full">
            <EmptyHint>
              No providers yet — add LM Studio, Unsloth Studio, Ollama or a custom endpoint.
            </EmptyHint>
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

// ------------------------------------------------------- Browser Profiles

function ProfilesTab({ toast }: { toast: (m: string) => void }) {
  const [rows, setRows] = useState<Array<Record<string, unknown>>>([]);
  const [name, setName] = useState("");
  const load = useCallback(async () => {
    try {
      setRows(((await api.v4Profiles()).profiles ?? []) as Array<Record<string, unknown>>);
    } catch {
      setRows([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Browser Profiles</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        Durable Chromium profiles — a run with a profileId reuses its cookies
        and storage instead of a throwaway context.
      </p>
      <div className="mb-4 grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
        {rows.map((p) => (
          <RowCard key={String(p.id)}>
            <div className="mb-2 flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(p.name ?? "profile")}</span>
              <Pill>{String(p.kind ?? "chromium")}</Pill>
            </div>
            <div className="flex gap-2 text-[12px]">
              <button
                className="rounded-lg border border-hairline px-2.5 py-1.5 hover:bg-pill"
                onClick={async () => {
                  const next = window.prompt("Rename profile", String(p.name ?? ""));
                  if (!next?.trim()) return;
                  try {
                    await api.renameProfile(String(p.id), next.trim());
                    void load();
                    toast("profile renamed");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                Rename
              </button>
              <button
                className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.deleteProfile(String(p.id));
                    void load();
                    toast("profile deleted");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </RowCard>
        ))}
        {rows.length === 0 && <EmptyHint>No profiles yet — create one to persist cookies across runs.</EmptyHint>}
      </div>
      <div className="flex max-w-xl gap-2 rounded-2xl border border-hairline p-4">
        <input
          aria-label="New profile name"
          placeholder="New profile name"
          className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <button
          className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black"
          onClick={async () => {
            if (!name.trim()) return;
            try {
              await api.createProfile(name.trim());
              setName("");
              void load();
              toast("profile created");
            } catch (e) {
              toast(String(e));
            }
          }}
        >
          <Plus size={12} className="mr-1 inline" /> Create
        </button>
      </div>
    </div>
  );
}

// ------------------------------------------------------- Proxies & Stealth

function ProxiesTab({ toast }: { toast: (m: string) => void }) {
  const [rows, setRows] = useState<Array<Record<string, unknown>>>([]);
  const [stealth, setStealth] = useState<Record<string, unknown> | null>(null);
  const [form, setForm] = useState<Record<string, string>>({ name: "", kind: "http", url: "", country: "" });
  const load = useCallback(async () => {
    try {
      const doc = await api.proxies();
      setRows((doc.items ?? doc.providers ?? []) as Array<Record<string, unknown>>);
    } catch {
      setRows([]);
    }
    try {
      setStealth(await api.stealth());
    } catch {
      setStealth(null);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Proxies &amp; Stealth</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        Egress endpoints a browser session can ride, plus the honest stealth
        descriptor the runtime actually applies.
      </p>
      <div className="mb-4 grid grid-cols-1 gap-3 md:grid-cols-2">
        {rows.map((p) => (
          <RowCard key={String(p.id)}>
            <div className="mb-2 flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(p.name ?? "proxy")}</span>
              <Pill>{String(p.kind ?? "http")}</Pill>
              {p.country ? <Pill>{String(p.country)}</Pill> : null}
            </div>
            <div className="mb-2 truncate text-[11.5px] text-muted">{String(p.url ?? "")}</div>
            <div className="flex gap-2 text-[12px]">
              <button
                className="flex items-center gap-1 rounded-lg border border-hairline px-2.5 py-1.5 hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.checkProxyHealth(String(p.id));
                    void load();
                    toast("health probe recorded");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <RefreshCw size={12} /> Health check
              </button>
              <button
                aria-label="Delete proxy"
                className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.deleteProxy(String(p.id));
                    void load();
                    toast("proxy deleted");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </RowCard>
        ))}
        {rows.length === 0 && <EmptyHint>No proxy providers yet.</EmptyHint>}
      </div>
      <div className="mb-5 max-w-xl space-y-2 rounded-2xl border border-hairline p-4">
        <div className="flex gap-2">
          <input
            aria-label="Proxy name"
            placeholder="Name"
            className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
            value={form.name}
            onChange={(e) => setForm({ ...form, name: e.target.value })}
          />
          <select
            aria-label="Proxy kind"
            className="rounded-lg border border-hairline px-2 py-1.5 text-[12.5px]"
            value={form.kind}
            onChange={(e) => setForm({ ...form, kind: e.target.value })}
          >
            <option>http</option>
            <option>socks5</option>
          </select>
        </div>
        <input
          aria-label="Proxy URL"
          placeholder="URL (e.g. http://user:pass@proxy.example:8080)"
          className="w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={form.url}
          onChange={(e) => setForm({ ...form, url: e.target.value })}
        />
        <div className="flex gap-2">
          <input
            aria-label="Proxy country"
            placeholder="Country (optional)"
            className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
            value={form.country}
            onChange={(e) => setForm({ ...form, country: e.target.value })}
          />
          <button
            className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black"
            onClick={async () => {
              try {
                await api.createProxy(form);
                setForm({ name: "", kind: "http", url: "", country: "" });
                void load();
                toast("proxy provider saved");
              } catch (e) {
                toast(String(e));
              }
            }}
          >
            Save proxy
          </button>
        </div>
      </div>
      <h2 className="mb-2 text-[14px] font-semibold">Stealth descriptor</h2>
      <pre className="thin-scroll max-h-56 overflow-auto rounded-2xl border border-hairline bg-surface px-4 py-3 text-[12px]">
        {stealth ? JSON.stringify(stealth, null, 2) : "loading…"}
      </pre>
    </div>
  );
}

// ------------------------------------------------------------- Extensions

function ExtensionsTab({ toast }: { toast: (m: string) => void }) {
  const [rows, setRows] = useState<Array<Record<string, unknown>>>([]);
  const load = useCallback(async () => {
    try {
      setRows(((await api.extensions()).extensions ?? []) as Array<Record<string, unknown>>);
    } catch {
      setRows([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Extensions</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        MV3 extension ZIPs the runtime loads into every launched Chromium.
      </p>
      <div className="mb-4 grid grid-cols-1 gap-3 md:grid-cols-2">
        {rows.map((x) => {
          const enabled = x.enabled === true || x.enabled === undefined;
          return (
            <RowCard key={String(x.id)}>
              <div className="mb-2 flex items-center gap-2">
                <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(x.name ?? x.id)}</span>
                <Pill>{enabled ? "enabled" : "disabled"}</Pill>
              </div>
              <div className="mb-2 truncate text-[11.5px] text-muted">{String(x.version ?? "")}</div>
              <div className="flex gap-2 text-[12px]">
                <button
                  className="rounded-lg border border-hairline px-2.5 py-1.5 hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.setExtensionEnabled(String(x.id), !enabled);
                      void load();
                      toast(enabled ? "extension disabled" : "extension enabled");
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  {enabled ? "Disable" : "Enable"}
                </button>
                <button
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.deleteExtension(String(x.id));
                      void load();
                      toast("extension deleted");
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </RowCard>
          );
        })}
        {rows.length === 0 && <EmptyHint>No extensions uploaded yet.</EmptyHint>}
      </div>
      <label className="flex w-fit cursor-pointer items-center gap-1.5 rounded-xl border border-dashed border-hairline px-4 py-2.5 text-[13px] font-medium text-muted hover:bg-pill hover:text-ink">
        <Upload size={14} /> Upload MV3 ZIP
        <input
          type="file"
          accept=".zip"
          className="hidden"
          onChange={async (e) => {
            const f = e.target.files?.[0];
            e.target.value = "";
            if (!f) return;
            try {
              await api.uploadExtension(f);
              void load();
              toast("extension uploaded");
            } catch (err) {
              toast(String(err));
            }
          }}
        />
      </label>
    </div>
  );
}

// -------------------------------------------------- Workflows & Schedules

function WorkflowsSchedulesTab({ toast }: { toast: (m: string) => void }) {
  const [workflows, setWorkflows] = useState<Array<Record<string, unknown>>>([]);
  const [executions, setExecutions] = useState<Array<Record<string, unknown>>>([]);
  const [schedules, setSchedules] = useState<Array<Record<string, unknown>>>([]);
  const [specJson, setSpecJson] = useState("");
  const load = useCallback(async () => {
    try {
      setWorkflows(((await api.workflows()).workflows ?? []) as Array<Record<string, unknown>>);
    } catch {
      setWorkflows([]);
    }
    try {
      setExecutions(((await api.executions()).executions ?? []) as Array<Record<string, unknown>>);
    } catch {
      setExecutions([]);
    }
    try {
      setSchedules(((await api.schedules()).schedules ?? []) as Array<Record<string, unknown>>);
    } catch {
      setSchedules([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Workflows &amp; Schedules</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        Immutable workflow versions with digest-matched approval gates, the
        execution ledger with resume, and cron/interval schedules the
        background ticker fires.
      </p>

      <h2 className="mb-2 text-[14px] font-semibold">Workflows</h2>
      <div className="mb-4 space-y-2">
        {workflows.map((w) => (
          <RowCard key={String(w.id)}>
            <div className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(w.name ?? w.id)}</span>
              <Pill>v{String(w.version ?? "1")}</Pill>
              <button
                className="flex items-center gap-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.executeWorkflow(String(w.id));
                    void load();
                    toast("workflow executed");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <PlayCircle size={12} /> Execute
              </button>
            </div>
          </RowCard>
        ))}
        {workflows.length === 0 && <EmptyHint>No workflows yet — create one below (immutable JSON spec).</EmptyHint>}
      </div>
      <div className="mb-5 max-w-xl space-y-2 rounded-2xl border border-hairline p-4">
        <textarea
          aria-label="Workflow spec JSON"
          placeholder='{"name": "demo", "steps": [...]}'
          className="thin-scroll h-24 w-full resize-none rounded-lg border border-hairline px-2.5 py-1.5 font-mono text-[12px]"
          value={specJson}
          onChange={(e) => setSpecJson(e.target.value)}
        />
        <button
          className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black"
          onClick={async () => {
            try {
              await api.createWorkflow(JSON.parse(specJson) as Record<string, unknown>);
              setSpecJson("");
              void load();
              toast("workflow created");
            } catch (e) {
              toast(String(e));
            }
          }}
        >
          Create workflow
        </button>
      </div>

      <h2 className="mb-2 text-[14px] font-semibold">Execution ledger</h2>
      <div className="mb-5 space-y-2">
        {executions.map((x) => (
          <RowCard key={String(x.id)}>
            <div className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[12.5px] font-mono">{String(x.id)}</span>
              <Pill>{String(x.status ?? "?")}</Pill>
              {["awaiting_approval", "paused", "failed"].includes(String(x.status ?? "")) && (
                <button
                  className="rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.resumeExecution(String(x.id));
                      void load();
                      toast("execution resumed");
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  Resume
                </button>
              )}
            </div>
          </RowCard>
        ))}
        {executions.length === 0 && <EmptyHint>No executions recorded.</EmptyHint>}
      </div>

      <h2 className="mb-2 text-[14px] font-semibold">Schedules</h2>
      <div className="mb-4 space-y-2">
        {schedules.map((s) => {
          const enabled = s.enabled === true;
          return (
            <RowCard key={String(s.id)}>
              <div className="flex items-center gap-2">
                <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(s.name ?? s.id)}</span>
                <Pill>{String(s.cron ?? s.interval ?? "")}</Pill>
                <Pill>{enabled ? "enabled" : "disabled"}</Pill>
                <button
                  className="rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.enableSchedule(String(s.id), !enabled);
                      void load();
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  {enabled ? "Disable" : "Enable"}
                </button>
                <button
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.deleteSchedule(String(s.id));
                      void load();
                      toast("schedule deleted");
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </RowCard>
          );
        })}
        {schedules.length === 0 && <EmptyHint>No schedules yet.</EmptyHint>}
      </div>
      <p className="max-w-xl text-[12px] text-muted">
        Create schedules with{" "}
        <code className="rounded bg-pill px-1">POST /api/v4/schedules</code> (name,
        cron/interval, workflowId) — the body schema is validated server-side, so
        this tab lists and toggles them while the CLI/SDK can mint them.
      </p>
    </div>
  );
}

// ----------------------------------------------------------------- Teams

function TeamsTab({ toast }: { toast: (m: string) => void }) {
  const [rows, setRows] = useState<Array<Record<string, unknown>>>([]);
  const [handoffs, setHandoffs] = useState<Array<Record<string, unknown>> | null>(null);
  const [handoffsTeam, setHandoffsTeam] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setRows(((await api.teams()).teams ?? []) as Array<Record<string, unknown>>);
    } catch {
      setRows([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Teams</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        Multi-agent waves with task graphs and the human-handoff ledger.
      </p>
      <div className="mb-4 grid grid-cols-1 gap-3 md:grid-cols-2">
        {rows.map((t) => (
          <RowCard key={String(t.id)}>
            <div className="mb-2 flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(t.id)}</span>
              <Pill>{String(t.status ?? "created")}</Pill>
            </div>
            <button
              className="rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] hover:bg-pill"
              onClick={async () => {
                try {
                  const doc = await api.teamHandoffs(String(t.id));
                  setHandoffs((doc.handoffs ?? []) as Array<Record<string, unknown>>);
                  setHandoffsTeam(String(t.id));
                } catch (e) {
                  toast(String(e));
                }
              }}
            >
              Handoff ledger
            </button>
          </RowCard>
        ))}
        {rows.length === 0 && <EmptyHint>No teams yet — create one with the CLI/SDK (POST /api/v4/teams {"{spec}"}) or the ledger below stays honest.</EmptyHint>}
      </div>
      {handoffsTeam && (
        <div>
          <h2 className="mb-2 text-[14px] font-semibold">Handoffs — {handoffsTeam}</h2>
          <pre className="thin-scroll max-h-64 overflow-auto rounded-2xl border border-hairline bg-surface px-4 py-3 text-[12px]">
            {JSON.stringify(handoffs ?? [], null, 2)}
          </pre>
        </div>
      )}
    </div>
  );
}

// ------------------------------------------------- Integrations & Webhooks

function IntegrationsWebhooksTab({ toast }: { toast: (m: string) => void }) {
  const [integrations, setIntegrations] = useState<Array<Record<string, unknown>>>([]);
  const [webhooks, setWebhooks] = useState<Array<Record<string, unknown>>>([]);
  const [form, setForm] = useState({ url: "", secret: "", events: "run.completed,run.failed", format: "json" });
  const load = useCallback(async () => {
    try {
      setIntegrations(((await api.integrations()).integrations ?? []) as Array<Record<string, unknown>>);
    } catch {
      setIntegrations([]);
    }
    try {
      setWebhooks(((await api.webhooks()).webhooks ?? []) as Array<Record<string, unknown>>);
    } catch {
      setWebhooks([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Integrations &amp; Webhooks</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        OAuth-capable integrations (connect via the real OAuth flow when the
        operator configures provider apps) and signed outbound webhooks with a
        delivery ledger.
      </p>
      <h2 className="mb-2 text-[14px] font-semibold">Integrations</h2>
      <div className="mb-5 grid grid-cols-1 gap-2 md:grid-cols-2">
        {integrations.map((i) => (
          <RowCard key={String(i.provider)}>
            <div className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(i.display_name ?? i.provider)}</span>
              <Pill>{i.is_connected === true ? "connected" : "disconnected"}</Pill>
              {i.is_connected === true && (
                <button
                  className="rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.disconnectIntegration(String(i.provider));
                      void load();
                      toast("integration disconnected");
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  Disconnect
                </button>
              )}
            </div>
          </RowCard>
        ))}
        {integrations.length === 0 && <EmptyHint>Catalog unavailable.</EmptyHint>}
      </div>

      <h2 className="mb-2 text-[14px] font-semibold">Webhooks</h2>
      <div className="mb-4 space-y-2">
        {webhooks.map((w) => {
          const enabled = w.enabled === true;
          return (
            <RowCard key={String(w.id)}>
              <div className="flex items-center gap-2">
                <span className="min-w-0 flex-1 truncate text-[12.5px] font-mono">{String(w.url ?? "")}</span>
                <Pill>{enabled ? "enabled" : "disabled"}</Pill>
                <button
                  className="rounded-lg border border-hairline px-2.5 py-1.5 text-[12px] hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.updateWebhook(String(w.id), { enabled: !enabled });
                      void load();
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  {enabled ? "Disable" : "Enable"}
                </button>
                <button
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                  onClick={async () => {
                    try {
                      await api.deleteWebhook(String(w.id));
                      void load();
                      toast("webhook deleted");
                    } catch (e) {
                      toast(String(e));
                    }
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </RowCard>
          );
        })}
        {webhooks.length === 0 && <EmptyHint>No webhooks registered.</EmptyHint>}
      </div>
      <div className="max-w-xl space-y-2 rounded-2xl border border-hairline p-4">
        <input
          aria-label="Webhook URL"
          placeholder="POST target URL"
          className="w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={form.url}
          onChange={(e) => setForm({ ...form, url: e.target.value })}
        />
        <div className="flex gap-2">
          <input
            aria-label="Webhook secret"
            placeholder="HMAC secret (optional)"
            className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
            value={form.secret}
            onChange={(e) => setForm({ ...form, secret: e.target.value })}
          />
          <select
            aria-label="Webhook format"
            className="rounded-lg border border-hairline px-2 py-1.5 text-[12.5px]"
            value={form.format}
            onChange={(e) => setForm({ ...form, format: e.target.value })}
          >
            <option>json</option>
            <option>form</option>
          </select>
        </div>
        <input
          aria-label="Webhook events"
          placeholder="run.completed,run.failed"
          className="w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={form.events}
          onChange={(e) => setForm({ ...form, events: e.target.value })}
        />
        <button
          className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black"
          onClick={async () => {
            try {
              await api.createWebhook({
                url: form.url,
                secret: form.secret,
                events: form.events.split(",").map((s) => s.trim()).filter(Boolean),
                format: form.format,
                enabled: true,
              });
              setForm({ url: "", secret: "", events: "run.completed,run.failed", format: "json" });
              void load();
              toast("webhook created");
            } catch (e) {
              toast(String(e));
            }
          }}
        >
          Create webhook
        </button>
      </div>
    </div>
  );
}

// ------------------------------------------------------ Approvals & Secrets

function ApprovalsSecretsTab({ toast }: { toast: (m: string) => void }) {
  const [runId, setRunId] = useState("");
  const [approvals, setApprovals] = useState<Array<Record<string, unknown>> | null>(null);
  const [secrets, setSecrets] = useState<Array<Record<string, unknown>>>([]);
  const [secretForm, setSecretForm] = useState({ name: "", value: "" });
  const load = useCallback(async () => {
    try {
      setSecrets(((await api.secrets()).secrets ?? []) as Array<Record<string, unknown>>);
    } catch {
      setSecrets([]);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return (
    <div>
      <h1 className="mb-1 text-[18px] font-semibold">Approvals &amp; Secrets</h1>
      <p className="mb-4 text-[12.5px] text-muted">
        Digest-locked approval gates (grant/deny is audit-logged) and the
        encrypted vault — the API never returns secret VALUES, only names.
      </p>
      <h2 className="mb-2 text-[14px] font-semibold">Approvals by run</h2>
      <div className="mb-4 flex max-w-xl gap-2">
        <input
          aria-label="Run id"
          placeholder="Run id"
          className="min-w-0 flex-1 rounded-lg border border-hairline px-2.5 py-1.5 font-mono text-[12px]"
          value={runId}
          onChange={(e) => setRunId(e.target.value)}
        />
        <button
          className="rounded-lg border border-hairline px-3 py-1.5 text-[12.5px] font-medium hover:bg-pill"
          onClick={async () => {
            try {
              const doc = await api.approvalsForRun(runId.trim());
              setApprovals((doc.approvals ?? []) as Array<Record<string, unknown>>);
            } catch (e) {
              toast(String(e));
            }
          }}
        >
          Load
        </button>
      </div>
      <div className="mb-5 space-y-2">
        {(approvals ?? []).map((a) => (
          <RowCard key={String(a.id)}>
            <div className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[12.5px] font-mono">{String(a.id)}</span>
              <Pill>{String(a.status ?? "pending")}</Pill>
              <Pill>{String(a.actionKind ?? a.action_kind ?? "")}</Pill>
              {String(a.status ?? "pending") === "pending" && (
                <>
                  <button
                    className="rounded-lg bg-emerald-600 px-2.5 py-1.5 text-[12px] font-medium text-white hover:bg-emerald-700"
                    onClick={async () => {
                      try {
                        await api.decideApproval(String(a.id), true);
                        toast("approved");
                        const doc = await api.approvalsForRun(runId.trim());
                        setApprovals((doc.approvals ?? []) as Array<Record<string, unknown>>);
                      } catch (e) {
                        toast(String(e));
                      }
                    }}
                  >
                    Approve
                  </button>
                  <button
                    className="rounded-lg border border-red-200 bg-red-50 px-2.5 py-1.5 text-[12px] font-medium text-red-700 hover:bg-red-100"
                    onClick={async () => {
                      try {
                        await api.decideApproval(String(a.id), false);
                        toast("denied");
                        const doc = await api.approvalsForRun(runId.trim());
                        setApprovals((doc.approvals ?? []) as Array<Record<string, unknown>>);
                      } catch (e) {
                        toast(String(e));
                      }
                    }}
                  >
                    Deny
                  </button>
                </>
              )}
            </div>
          </RowCard>
        ))}
        {approvals !== null && approvals.length === 0 && <EmptyHint>No approvals for this run.</EmptyHint>}
      </div>

      <h2 className="mb-2 text-[14px] font-semibold">Vault</h2>
      <div className="mb-4 space-y-2">
        {secrets.map((s) => (
          <RowCard key={String(s.id ?? s.name)}>
            <div className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{String(s.name ?? s.id)}</span>
              <button
                className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-muted hover:bg-pill"
                onClick={async () => {
                  try {
                    await api.deleteSecret(String(s.id ?? s.name));
                    void load();
                    toast("secret deleted");
                  } catch (e) {
                    toast(String(e));
                  }
                }}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </RowCard>
        ))}
        {secrets.length === 0 && <EmptyHint>Vault is empty (BYOK bearers live here too).</EmptyHint>}
      </div>
      <div className="max-w-xl space-y-2 rounded-2xl border border-hairline p-4">
        <input
          aria-label="Secret name"
          placeholder="Secret name"
          className="w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={secretForm.name}
          onChange={(e) => setSecretForm({ ...secretForm, name: e.target.value })}
        />
        <input
          aria-label="Secret value"
          type="password"
          placeholder="Secret value (stored encrypted, never displayed)"
          className="w-full rounded-lg border border-hairline px-2.5 py-1.5 text-[12.5px]"
          value={secretForm.value}
          onChange={(e) => setSecretForm({ ...secretForm, value: e.target.value })}
        />
        <button
          className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black"
          onClick={async () => {
            try {
              await api.importSecret(secretForm.name, secretForm.value);
              setSecretForm({ name: "", value: "" });
              void load();
              toast("secret imported");
            } catch (e) {
              toast(String(e));
            }
          }}
        >
          Import secret
        </button>
      </div>
    </div>
  );
}

// ------------------------------------------------------------ Diagnostics

function DiagnosticsTab() {
  const [doc, setDoc] = useState<Record<string, unknown> | null>(null);
  // ZDR (v1, wired v2.0.3): honest SQLite hygiene status + maintenance.
  const [zdr, setZdr] = useState<Record<string, unknown> | null>(null);
  const [maintRunning, setMaintRunning] = useState(false);
  const [maintNote, setMaintNote] = useState<string | null>(null);
  useEffect(() => {
    void api.diagnostics().then(setDoc).catch(() => setDoc(null));
    void api
      .zdrStatus()
      .then((d) => setZdr((d.zdr ?? d) as Record<string, unknown>))
      .catch(() => setZdr(null));
  }, []);
  const runMaintenance = async () => {
    setMaintRunning(true);
    setMaintNote(null);
    try {
      const r = await api.zdrMaintenance();
      const ok = r.ok !== false;
      setMaintNote(
        ok
          ? "maintenance complete — WAL checkpointed, temp worker files removed"
          : `maintenance reported a problem: ${JSON.stringify(r.report ?? r)}`,
      );
      const d = await api.zdrStatus();
      setZdr((d.zdr ?? d) as Record<string, unknown>);
    } catch (e) {
      setMaintNote(`maintenance failed: ${String(e)}`);
    } finally {
      setMaintRunning(false);
    }
  };
  return (
    <div>
      <h1 className="mb-3 text-[18px] font-semibold">Diagnostics</h1>
      <pre className="thin-scroll max-h-[40vh] overflow-auto rounded-2xl border border-hairline bg-surface px-4 py-3 text-[12px] leading-relaxed">
        {doc ? JSON.stringify(doc, null, 2) : "loading…"}
      </pre>
      <div className="mt-4 rounded-2xl border border-hairline p-4">
        <h2 className="mb-1 text-[14px] font-semibold">Zero Data Retention</h2>
        <p className="mb-3 text-[12.5px] text-muted">
          SQLite hygiene, live: page counts, freelist and WAL size. &ldquo;Run
          maintenance&rdquo; checkpoints the WAL and removes temp worker files in
          place.
        </p>
        <pre className="thin-scroll max-h-44 overflow-auto rounded-xl border border-hairline bg-surface px-3 py-2 text-[11.5px]">
          {zdr ? JSON.stringify(zdr, null, 2) : "loading…"}
        </pre>
        <div className="mt-3 flex items-center gap-3">
          <button
            disabled={maintRunning}
            className="rounded-lg bg-ink px-3 py-1.5 text-[12.5px] font-medium text-white hover:bg-black disabled:opacity-40"
            onClick={() => void runMaintenance()}
          >
            {maintRunning ? "Running…" : "Run maintenance"}
          </button>
          {maintNote && <span className="text-[11.5px] text-muted">{maintNote}</span>}
        </div>
      </div>
      <p className="mt-3 text-[12.5px] text-muted">
        Zero-telemetry status: the deny list blocks every known analytics
        endpoint; nothing leaves this machine.
      </p>
    </div>
  );
}
