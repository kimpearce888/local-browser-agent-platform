/**
 * Typed read-model client for the `/api/v1` control-plane surface
 * (M1-10, ADR-020). GET-only by contract — the platform is read-only
 * from the UI until M1-11's acceptance flow.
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
}
