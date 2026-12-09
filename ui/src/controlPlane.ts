/**
 * Typed client for the control plane (M1-10 read model, ADR-020; M7-08
 * adds the REAL write surface — profiles, runs, sessions — plus the
 * stealth descriptor and webhook ledger. Writes go through the same
 * v4 API the tests drive; the server is the law, refusals render.
 */

export interface Check {
  id: string;
  label: string;
  status: "ok" | "warn" | "fail";
  detail: string;
  required: boolean;
}

export interface Diagnostics {
  checks: Check[];
  ready: boolean;
}

export interface Browsers {
  executable: string | null;
  found: boolean;
  download_available: boolean;
  cache_root: string;
  defaults: { headless: boolean; remote_debugging_port: number; viewport: { width: number; height: number } };
  note: string;
}

export interface ProfileRow {
  id: string;
  name: string;
  current_version: number;
  chrome_kind: string;
  last_used_at?: string;
  created_at: string;
  live_sessions: number;
}

export interface SessionRow {
  session_id: string;
  profile_id: string;
  snapshot_version: number;
  used_at: string;
}

export interface RunRow {
  id: string;
  project_id: string;
  session_id: string;
  run_status: string;
  is_done: boolean;
  is_successful: boolean | null;
  judgement?: string;
  final_result?: string;
  created_at: string;
  updated_at: string;
}

export interface EventRow {
  sequence: number;
  run_id: string;
  kind: string;
  payload: unknown;
  occurred_at: string;
}

export interface ModelProvider {
  provider: string;
  reachable: boolean;
  models: { model_id: string; model_type: string; ctx_tokens?: number; vision: boolean; loaded: boolean }[];
  detail?: string;
}

export interface AgentsContract {
  contract: {
    clamp: { context_overhead_factor: number; context_safety_factor: number; browser_use_default_max_context_chars: number };
    dialects: string[];
    worker_modules: string[];
    roles: string[];
  };
  note: string;
}

export interface StealthDescriptor {
  kind: string;
  origin: string;
  binaryPath?: string | null;
  fingerprint: {
    locale: string;
    timezoneId: string;
    viewport: [number, number];
    screen: [number, number];
    userAgentOverride?: string | null;
  };
  capabilities: string[];
  honestNote: string;
  note?: string | null;
}

export interface WebhookRow {
  id: string;
  url: string;
  events: string[];
  format: string;
  enabled: boolean;
  createdAt: string;
}

export interface WebhookDelivery {
  id: string;
  event: string;
  status: string;
  attempts: number;
  nextAttemptAt?: string | null;
  responseCode?: number | null;
  lastError?: string | null;
  createdAt: string;
}

export class QueryError extends Error {
  constructor(
    readonly path: string,
    readonly status: number,
  ) {
    super(`${path} failed with HTTP ${status}`);
  }
}

export class ControlPlaneApi {
  constructor(private readonly baseUrl: string = "") {}

  diagnostics(): Promise<Diagnostics> {
    return this.getJson<Diagnostics>("/api/v1/diagnostics");
  }

  browsers(): Promise<Browsers> {
    return this.getJson<Browsers>("/api/v1/browsers");
  }

  profiles(): Promise<{ profiles: ProfileRow[] }> {
    return this.getJson<{ profiles: ProfileRow[] }>("/api/v1/profiles");
  }

  sessions(): Promise<{ sessions: SessionRow[] }> {
    return this.getJson<{ sessions: SessionRow[] }>("/api/v1/sessions");
  }

  runs(project?: string, limit = 50): Promise<{ runs: RunRow[] }> {
    const params = new URLSearchParams({ limit: String(limit) });
    if (project) params.set("project", project);
    return this.getJson<{ runs: RunRow[] }>(`/api/v1/runs?${params}`);
  }

  runEvents(runId: string): Promise<{ events: EventRow[] }> {
    return this.getJson<{ events: EventRow[] }>(`/api/v1/runs/${encodeURIComponent(runId)}/events`);
  }

  models(): Promise<{ providers: ModelProvider[] }> {
    return this.getJson<{ providers: ModelProvider[] }>("/api/v1/models");
  }

  agents(): Promise<AgentsContract> {
    return this.getJson<AgentsContract>("/api/v1/agents");
  }

  private async getJson<T>(path: string): Promise<T> {
    const res = await fetch(`${this.baseUrl}${path}`, { headers: { Accept: "application/json" } });
    if (!res.ok) throw new QueryError(path, res.status);
    return (await res.json()) as T;
  }

  /** M7-08: the write surface — POST/PATCH/DELETE with JSON bodies. */
  private async sendJson<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await fetch(`${this.baseUrl}${path}`, {
      method,
      headers: { Accept: "application/json", "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    if (!res.ok) throw new QueryError(path, res.status);
    return (await res.json().catch(() => ({}))) as T;
  }

  // ------------------------------------------------------- writes (M7-08)

  createProfile(name: string): Promise<{ id: string; name: string }> {
    return this.sendJson("POST", "/api/v4/profiles", { name });
  }

  createRun(task: string, model?: string, sessionId?: string): Promise<{ sessionId?: string; id?: string; [k: string]: unknown }> {
    const body: Record<string, string> = { task };
    if (model) body.model = model;
    if (sessionId) body.session_id = sessionId;
    return this.sendJson("POST", "/api/v4/runs", body);
  }

  launchBrowser(task: string): Promise<{ id: string; [k: string]: unknown }> {
    return this.sendJson("POST", "/api/v4/browsers", { task });
  }

  stopBrowser(sessionId: string): Promise<unknown> {
    return this.sendJson("POST", `/api/v4/browsers/${encodeURIComponent(sessionId)}`, { action: "stop" });
  }

  // ------------------------------------------------- reads (M7-08 extras)

  stealth(): Promise<StealthDescriptor> {
    return this.getJson<StealthDescriptor>("/api/v4/stealth");
  }

  webhooks(): Promise<{ items: WebhookRow[] }> {
    return this.getJson<{ items: WebhookRow[] }>("/api/v4/webhooks");
  }

  webhookDeliveries(webhookId: string): Promise<{ items: WebhookDelivery[] }> {
    return this.getJson<{ items: WebhookDelivery[] }>(
      `/api/v4/webhooks/${encodeURIComponent(webhookId)}/deliveries`,
    );
  }
}
