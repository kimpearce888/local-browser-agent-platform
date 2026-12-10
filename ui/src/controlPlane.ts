/**
 * Typed client for the control plane (M1-10 read model, ADR-020; M7-08
 * adds the REAL write surface — profiles, runs, sessions — plus the
 * stealth descriptor and webhook ledger; M9-01 adds the proxy provider,
 * extension, integration, approval, secret, and IAM surfaces). Writes
 * go through the same v4 API the tests drive; the server is the law,
 * refusals render.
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
  /** The judge's verdict VERBATIM (PSD §4) — shape varies by producer. */
  judgement?: unknown;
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
  hasSecret?: boolean;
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

// ------------------------------------------------- M9-01 read/write models

export interface ProxyProviderRow {
  id: string;
  name: string;
  kind: string;
  url: string;
  username: string;
  /** The server masks secrets — a literal "••••" when set. */
  password: string;
  country: string;
  sticky: boolean;
  costPerGbCents: number;
  status: string;
  latencyMs: number;
}

export interface ProxyProviderHealth {
  status: "healthy" | "unhealthy";
  latencyMs: number;
  targetUrl: string;
  error?: string | null;
}

export interface ExtensionRow {
  id: string;
  name: string;
  version: string;
  sha256?: string;
  size?: number;
  enabled?: boolean;
  createdAt: string;
}

export interface ExtensionList {
  items: ExtensionRow[];
  totalItems: number;
  pageNumber: number;
  pageSize: number;
}

export interface IntegrationRow {
  provider: string;
  display_name: string;
  description: string;
  category: string;
  is_connected: boolean;
  auth_type: string;
}

export interface ApprovalRow {
  id: string;
  run_id: string;
  session_id?: string | null;
  action_kind: string;
  action_digest: string;
  status: string;
  created_at: string;
  decided_at?: string | null;
  consumed_at?: string | null;
}

export interface SecretMetadataRow {
  id: string;
  name: string;
  kind: string;
  domain_binding?: string | null;
  created_at: string;
  updated_at: string;
}

export interface IamMe {
  user: { id: string; email: string; platform_admin: boolean };
  token: { id: string; name: string; scopes: string[] };
}

export interface AuditVerify {
  ok: boolean;
  audit_chain_head?: string | null;
  error?: string;
}

export interface TeamRow {
  id: string;
  name: string;
  createdAt: string;
}

export interface WorkspaceRow {
  id: string;
  name?: string | null;
  archived: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface SessionShareRow {
  id: string;
  shareToken: string;
  sessionId: string;
  isActive: boolean;
  viewCount: number;
  createdAt: string;
  shareUrl: string;
}

export interface WorkflowRow {
  id: string;
  name: string;
  version: number;
  sourceRunId: string | null;
  createdAt: string;
}

export interface WorkflowExecutionRow {
  id: string;
  workflow_id: string;
  version: number;
  run_id: string;
  status: string; // running | awaiting_approval | completed | failed
  cursor: number;
  created_at: string;
  updated_at: string;
}

export interface RecordingRow {
  sessionId: string;
  recording: { ext: string; sizeBytes: number } | null;
  hasHar: boolean;
  harSizeBytes?: number;
}

export interface HarSummary {
  sessionId: string;
  entryCount: number;
  totalResponseBytes: number;
  hosts: Record<string, number>;
  statusCounts: Record<string, number>;
  redaction: string;
}

export interface ScheduleRow {
  id: string;
  name: string;
  kind: string; // cron | interval | webhook
  workflow_id: string;
  version: number;
  overlap_policy: string;
  enabled: boolean;
  last_fired_at: string | null;
  created_at: string;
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

  // ------------------------------------------- reads/writes (M9-01 pages)

  proxyProviders(): Promise<{ items: ProxyProviderRow[] }> {
    return this.getJson<{ items: ProxyProviderRow[] }>("/api/v4/proxies/providers");
  }

  createProxyProvider(values: Record<string, string>): Promise<ProxyProviderRow> {
    return this.sendJson("POST", "/api/v4/proxies/providers", values);
  }

  deleteProxyProvider(providerId: string): Promise<unknown> {
    return this.sendJson("DELETE", `/api/v4/proxies/providers/${encodeURIComponent(providerId)}`);
  }

  checkProxyProviderHealth(providerId: string): Promise<ProxyProviderHealth> {
    // The handler's Json extractor needs a body — {} uses the default target.
    return this.sendJson("POST", `/api/v4/proxies/providers/${encodeURIComponent(providerId)}/health`, {});
  }

  extensions(): Promise<ExtensionList> {
    return this.getJson<ExtensionList>("/api/v4/extensions?pageSize=100");
  }

  /** Multipart upload — the ONLY form-encoded write (zip bytes + name). */
  uploadExtension(file: File): Promise<ExtensionRow> {
    const form = new FormData();
    form.append("file", file, file.name);
    return this.sendForm<ExtensionRow>("POST", "/api/v4/extensions", form);
  }

  setExtensionEnabled(extensionId: string, enabled: boolean): Promise<unknown> {
    return this.sendJson("PATCH", `/api/v4/extensions/${encodeURIComponent(extensionId)}`, { enabled });
  }

  deleteExtension(extensionId: string): Promise<unknown> {
    return this.sendJson("DELETE", `/api/v4/extensions/${encodeURIComponent(extensionId)}`);
  }

  integrations(): Promise<{ integrations: IntegrationRow[] }> {
    return this.getJson<{ integrations: IntegrationRow[] }>("/api/v4/integrations");
  }

  disconnectIntegration(provider: string): Promise<unknown> {
    return this.sendJson("POST", `/api/v4/integrations/${encodeURIComponent(provider)}/disconnect`);
  }

  createWebhook(url: string, secret?: string): Promise<WebhookRow> {
    return this.sendJson("POST", "/api/v4/webhooks", { url, secret: secret ?? "" });
  }

  setWebhookEnabled(webhookId: string, enabled: boolean): Promise<unknown> {
    return this.sendJson("PATCH", `/api/v4/webhooks/${encodeURIComponent(webhookId)}`, { enabled });
  }

  deleteWebhook(webhookId: string): Promise<unknown> {
    return this.sendJson("DELETE", `/api/v4/webhooks/${encodeURIComponent(webhookId)}`);
  }

  testWebhook(webhookId: string): Promise<unknown> {
    return this.sendJson("POST", `/api/v4/webhooks/${encodeURIComponent(webhookId)}/test`);
  }

  approvalsForRun(runId: string): Promise<{ ok: boolean; approvals: ApprovalRow[] }> {
    return this.getJson<{ ok: boolean; approvals: ApprovalRow[] }>(
      `/api/v4/approvals?runId=${encodeURIComponent(runId)}`,
    );
  }

  /** Each endpoint injects its own {grant: …} body — pick the right one. */
  grantApproval(approvalId: string): Promise<unknown> {
    return this.sendJson("POST", `/api/v4/approvals/${encodeURIComponent(approvalId)}/grant`, {});
  }

  denyApproval(approvalId: string): Promise<unknown> {
    return this.sendJson("POST", `/api/v4/approvals/${encodeURIComponent(approvalId)}/deny`, {});
  }

  secrets(): Promise<{ ok: boolean; secrets: SecretMetadataRow[] }> {
    return this.getJson<{ ok: boolean; secrets: SecretMetadataRow[] }>("/api/v1/secrets");
  }

  createSecret(name: string, kind: string, value: string): Promise<{ ok?: boolean; id?: string }> {
    return this.sendJson("POST", "/api/v1/secrets", { name, kind, value });
  }

  deleteSecret(secretId: string): Promise<unknown> {
    return this.sendJson("DELETE", `/api/v1/secrets/${encodeURIComponent(secretId)}`);
  }

  iamMe(): Promise<IamMe> {
    return this.getJson<IamMe>("/api/v1/iam/me");
  }

  auditVerify(): Promise<AuditVerify> {
    return this.getJson<AuditVerify>("/api/v1/iam/audit/verify");
  }

  // ------------------------------------------- M9-02: teams + workspaces

  teams(): Promise<{ items: TeamRow[]; totalItems: number }> {
    return this.getJson<{ items: TeamRow[]; totalItems: number }>("/api/v4/teams");
  }

  workspaces(): Promise<{ items: WorkspaceRow[]; totalItems: number }> {
    return this.getJson<{ items: WorkspaceRow[]; totalItems: number }>("/api/v4/workspaces");
  }

  createWorkspace(name?: string): Promise<WorkspaceRow> {
    return name
      ? this.sendJson("POST", "/api/v4/workspaces", { name })
      : this.sendJson("POST", "/api/v4/workspaces");
  }

  archiveWorkspace(workspaceId: string): Promise<unknown> {
    return this.sendJson("PATCH", `/api/v4/workspaces/${encodeURIComponent(workspaceId)}`, {
      archived: true,
    });
  }

  // ---------------------------------- M9-03: share capability (M2-07 seam)

  /** GET the share state — `null` is the honest "never shared" v4 contract. */
  sessionShare(sessionId: string): Promise<SessionShareRow | null> {
    return this.getJson<SessionShareRow | null>(
      `/api/v4/sessions/${encodeURIComponent(sessionId)}/share`,
    );
  }

  /** POST = enable (token reuse, fresh TTL) or re-grant a revoked share. */
  enableShare(sessionId: string): Promise<SessionShareRow> {
    return this.sendJson("POST", `/api/v4/sessions/${encodeURIComponent(sessionId)}/share`);
  }

  /** PUT = durable revoke; the wire contract wants `isActive` (bool). */
  revokeShare(sessionId: string): Promise<SessionShareRow> {
    return this.sendJson("PUT", `/api/v4/sessions/${encodeURIComponent(sessionId)}/share`, {
      isActive: false,
    });
  }

  // --------------------- M9-05: workflows & schedules (M3-07 surface)

  /** The collection list (M9-05) — one row per workflow, latest version. */
  workflows(): Promise<{ items: WorkflowRow[]; totalItems: number }> {
    return this.getJson<{ items: WorkflowRow[]; totalItems: number }>("/api/v4/workflows");
  }

  /** The per-workflow executions ledger (workflowId is REQUIRED by the wire). */
  executions(workflowId: string): Promise<{ executions: WorkflowExecutionRow[] }> {
    return this.getJson<{ executions: WorkflowExecutionRow[] }>(
      `/api/v4/executions?workflowId=${encodeURIComponent(workflowId)}`,
    );
  }

  schedules(): Promise<{ schedules: ScheduleRow[] }> {
    return this.getJson<{ schedules: ScheduleRow[] }>("/api/v4/schedules");
  }

  /** POST /{id}/enable — the wire is an explicit toggle, not an idempotent set. */
  setScheduleEnabled(scheduleId: string, enabled: boolean): Promise<{ enabled: boolean }> {
    return this.sendJson("POST", `/api/v4/schedules/${encodeURIComponent(scheduleId)}/enable`, {
      enabled,
    });
  }

  // --------------------- M10-05: recordings + workflow controls

  recordings(): Promise<{ items: RecordingRow[]; totalItems: number }> {
    return this.getJson<{ items: RecordingRow[]; totalItems: number }>("/api/v4/recordings");
  }

  harSummary(sessionId: string): Promise<HarSummary> {
    return this.getJson<HarSummary>(
      `/api/v4/recordings/${encodeURIComponent(sessionId)}/har-summary`,
    );
  }

  /** Raw <video>/<download> URLs (the wire serves bytes, not JSON). */
  recordingVideoUrl(sessionId: string): string {
    return `/api/v4/recordings/${encodeURIComponent(sessionId)}/video`;
  }

  recordingHarUrl(sessionId: string): string {
    return `/api/v4/recordings/${encodeURIComponent(sessionId)}/har`;
  }

  /** M9-05 create passthrough — the Workflows page's Create control. */
  createWorkflow(definition: unknown): Promise<{ workflowId: string; name: string; version: number }> {
    return this.sendJson("POST", "/api/v4/workflows", { definition });
  }

  /** POST /{id}/execute — the Workflows page's Execute control. */
  executeWorkflow(workflowId: string): Promise<Record<string, unknown>> {
    return this.sendJson(
      "POST",
      `/api/v4/workflows/${encodeURIComponent(workflowId)}/execute`,
      {},
    );
  }

  /** Multipart variant of sendJson — no Content-Type (browser sets the boundary). */
  private async sendForm<T>(method: string, path: string, form: FormData): Promise<T> {
    const res = await fetch(`${this.baseUrl}${path}`, { method, headers: { Accept: "application/json" }, body: form });
    if (!res.ok) throw new QueryError(path, res.status);
    return (await res.json().catch(() => ({}))) as T;
  }
}
