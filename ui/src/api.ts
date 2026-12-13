/**
 * M11-02/M11-03: the Studio's typed API client — one module that knows
 * every endpoint the backend serves, with honest result shapes (the
 * caller sees the JSON verbatim; nothing is invented client-side).
 */

export interface SessionRow {
  id: string;
  status: string;
  title?: string | null;
  task?: string | null;
  workspaceId?: string | null;
  latestRunId?: string | null;
  createdAt?: string;
}

export interface TimelineTurn {
  runId: string;
  prompt?: string | null;
  status: string;
  isSuccessful?: boolean | null;
  workedSeconds?: number;
  steps: Array<{ label: string; detail?: unknown }>;
  result?: string | null;
  judge?: unknown;
}

export interface Timeline {
  sessionId: string;
  title?: string | null;
  task?: string | null;
  status: string;
  browserSessionId?: string | null;
  workspaceId?: string | null;
  turns: TimelineTurn[];
}

export interface WorkspaceFile {
  path: string;
  size: number;
  lastModified?: string;
  url?: string;
  contentType?: string | null;
}

export interface ProviderRow {
  id: string;
  name: string;
  kind: string;
  baseUrl: string;
  dialect: string;
  models: string[];
  vaultSecret?: string | null;
  qualifiedAt?: string | null;
  qualification: { reachable?: boolean; error?: string; latencyMs?: number };
}

async function req<T>(path: string, init?: RequestInit): Promise<T> {
  const headers: Record<string, string> = {
    ...(init?.headers as Record<string, string> | undefined),
  };
  const key = localStorage.getItem("lbap.apiKey");
  if (key) headers["X-Browser-Use-API-Key"] = key;
  if (init?.body && !headers["Content-Type"]) {
    headers["Content-Type"] = "application/json";
  }
  const res = await fetch(path, { ...init, headers });
  const text = await res.text();
  const body = text ? JSON.parse(text) : {};
  if (!res.ok) {
    throw new Error(
      typeof body.error === "string"
        ? body.error
        : `HTTP ${res.status} on ${path}`,
    );
  }
  return body as T;
}

export const api = {
  // ---- sessions & runs
  sessions: () => req<{ items?: SessionRow[] }>("/api/v4/sessions"),
  createSession: (task: string) =>
    req<{ id: string }>("/api/v4/browsers", {
      method: "POST",
      body: JSON.stringify({ task }),
    }),
  timeline: (sessionId: string) => req<Timeline>(`/api/v4/sessions/${sessionId}/timeline`),
  // M11 audit: resolve (or lazily bind) the session's workspace so the
  // composer paperclip can upload before the first run exists.
  sessionWorkspace: (sessionId: string) =>
    req<{ workspaceId: string }>(`/api/v4/sessions/${sessionId}/workspace`, {
      method: "POST",
    }),
  createRun: (payload: {
    task: string;
    sessionId?: string;
    model?: string;
    providerId?: string;
    attachedFileIds?: string[];
    // M13-03 (D10): per-run composer overrides carried into the worker.
    useVision?: boolean;
    independentJudge?: boolean;
  }) =>
    req<{ id: string; sessionId?: string; status?: string }>("/api/v4/runs", {
      method: "POST",
      body: JSON.stringify(payload),
    }),
  runEvents: (runId: string) =>
    req<{ events?: unknown[] }>(`/api/v4/runs/${runId}/events`),
  // M13-01 (D1): the server registers cancel ONLY as POST
  // /api/v4/runs/{id}/cancel (v4.rs) — the old PATCH on /api/v4/runs/{id}
  // answered 405 Method Not Allowed and the Stop button never worked.
  cancelRun: (runId: string) =>
    req<unknown>(`/api/v4/runs/${runId}/cancel`, { method: "POST" }),

  // ---- providers (M11-02)
  providers: () => req<{ providers: ProviderRow[] }>("/api/v1/providers"),
  saveProvider: (p: Partial<ProviderRow> & { id: string }) =>
    req<ProviderRow>("/api/v1/providers", {
      method: "POST",
      body: JSON.stringify(p),
    }),
  deleteProvider: (id: string) =>
    req<{ deleted: boolean }>(`/api/v1/providers/${id}`, { method: "DELETE" }),
  qualifyProvider: (id: string) =>
    req<ProviderRow>(`/api/v1/providers/${id}/qualify`, { method: "POST" }),
  providerModels: () =>
    req<{ providers: Array<{ providerId: string; name: string; models: string[]; qualified: boolean }> }>(
      "/api/v1/providers/models",
    ),

  // ---- workspaces & files (M11-02)
  workspaceFiles: (wsId: string) =>
    req<{ files: WorkspaceFile[] }>(`/api/v4/workspaces/${wsId}/files`),
  fileDownloadUrl: (wsId: string, path: string) =>
    `/api/v4/workspaces/${wsId}/files/download?path=${encodeURIComponent(path)}`,
  fileByIdDownloadUrl: (wsId: string, fileId: string) =>
    `/api/v4/workspaces/${wsId}/files/${fileId}/download`,
  archiveUrl: (wsId: string) => `/api/v4/workspaces/${wsId}/archive.zip`,
  uploadFile: async (wsId: string, file: File) => {
    const form = new FormData();
    form.append("files", file);
    const key = localStorage.getItem("lbap.apiKey");
    const res = await fetch(`/api/v4/workspaces/${wsId}/files/upload`, {
      method: "POST",
      body: form,
      headers: key ? { "X-Browser-Use-API-Key": key } : undefined,
    });
    if (!res.ok) throw new Error(`upload failed: HTTP ${res.status}`);
    return (await res.json()) as unknown;
  },

  // ---- browsers / viewer
  browsers: () => req<{ items?: unknown[] }>("/api/v4/browsers"),
  stopBrowser: (sessionId: string) =>
    req<unknown>(`/api/v4/browsers/${sessionId}`, {
      method: "PATCH",
      body: JSON.stringify({ action: "stop" }),
    }),
  viewerStreamUrl: (sessionId: string) =>
    `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/v1/viewer/${sessionId}/stream`,
  viewerLiveUrl: (sessionId: string) => `/api/v1/viewer/${sessionId}/live`,

  // ---- recordings & HAR
  recordingVideoUrl: (sessionId: string) => {
    // <video src> loads bypass fetch() and cannot attach custom headers,
    // so the playback URL carries the local key as a query param (the
    // auth gate accepts it ONLY on this media path — M11 audit: a bare
    // src 401'd the moment LBAP_API_KEY was set).
    const key = localStorage.getItem("lbap.apiKey");
    const q = key ? `?key=${encodeURIComponent(key)}` : "";
    return `/api/v4/recordings/${sessionId}/video${q}`;
  },
  recordingHar: (sessionId: string) =>
    req<{ log?: { entries?: Array<{ request?: { url?: string }; response?: { status?: number } }> } }>(
      `/api/v4/recordings/${sessionId}/har`,
    ),

  // ---- share
  shareSession: (sessionId: string) =>
    req<{ shareUrl?: string; share_token?: string }>(
      `/api/v4/sessions/${sessionId}/share`,
      { method: "POST" },
    ),
  revokeSession: (sessionId: string) =>
    req<unknown>(`/api/v4/sessions/${sessionId}/share`, { method: "DELETE" }),

  // ---- local API key (M11-02)
  localApiKey: () =>
    req<{ key: string; header: string }>("/api/v1/local-api-key"),
  rotateApiKey: () =>
    req<{ key: string }>("/api/v1/local-api-key/rotate", { method: "POST" }),
  // M13-01 (D8): seed the shared local key at UI boot — under an enabled
  // LBAP_API_KEY gate every /api/v4 call needs the key EVEN on loopback
  // (auth.rs), and <a download> links cannot carry headers. Idempotent:
  // only fetches when no key is stored yet.
  seedApiKey: async (): Promise<void> => {
    if (localStorage.getItem("lbap.apiKey")) return;
    try {
      const doc = await api.localApiKey();
      if (doc?.key) localStorage.setItem("lbap.apiKey", doc.key);
    } catch {
      // server unreachable or gate OFF — later calls retry honestly.
    }
  },
  // M13-01 (D6/D7): authenticated byte download — <a href> cannot carry
  // the X-Browser-Use-API-Key header, so archive.zip / per-file / .har
  // downloads under an enabled gate 401'd. fetch() can; the bytes land
  // as a Blob and a temporary anchor triggers the save dialog.
  downloadBlob: async (url: string, filename: string): Promise<void> => {
    const key = localStorage.getItem("lbap.apiKey");
    const res = await fetch(url, {
      headers: key ? { "X-Browser-Use-API-Key": key } : undefined,
    });
    if (!res.ok) throw new Error(`download failed: HTTP ${res.status} on ${url}`);
    const blob = await res.blob();
    const objectUrl = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = objectUrl;
    anchor.download = filename;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    setTimeout(() => URL.revokeObjectURL(objectUrl), 10_000);
  },

  // ---- misc product views
  models: () => req<{ providers?: unknown[] }>("/api/v1/models"),
  diagnostics: () => req<Record<string, unknown>>("/api/v1/diagnostics"),
  profiles: () => req<{ profiles?: unknown[] }>("/api/v1/profiles"),
  runs: () => req<{ runs?: unknown[] }>("/api/v1/runs"),
  meta: () => req<Record<string, unknown>>("/api/v1/meta"),

  // ---- M13-04: every Configuration tab binds the durable surfaces
  // that already exist server-side (no placeholder tabs anymore).

  // Sessions: live cost + rename (D13/D14).
  sessionCost: (id: string) =>
    req<{
      inputTokens?: number;
      outputTokens?: number;
      llmCostUsd?: string;
      browserMinutes?: number;
      proxyBytes?: number;
      totalCostUsd?: string;
    }>(`/api/v4/sessions/${id}/cost`),
  renameSession: (id: string, title: string) =>
    req<unknown>(`/api/v4/sessions/${id}`, {
      method: "PATCH",
      body: JSON.stringify({ title }),
    }),

  // Browser profiles (v4 CRUD).
  v4Profiles: () => req<{ profiles?: unknown[] }>("/api/v4/profiles"),
  createProfile: (name: string) =>
    req<unknown>("/api/v4/profiles", { method: "POST", body: JSON.stringify({ name }) }),
  renameProfile: (id: string, name: string) =>
    req<unknown>(`/api/v4/profiles/${id}`, {
      method: "PATCH",
      body: JSON.stringify({ name }),
    }),
  deleteProfile: (id: string) =>
    req<unknown>(`/api/v4/profiles/${id}`, { method: "DELETE" }),

  // Proxy providers + stealth descriptor (M7-04 provider registry —
  // routes MUST match crates/api-server v4.rs; guarded by
  // scripts/route_contract.py in CI).
  proxies: () => req<{ items?: unknown[]; providers?: unknown[] }>("/api/v4/proxies/providers"),
  createProxy: (body: Record<string, unknown>) =>
    req<unknown>("/api/v4/proxies/providers", { method: "POST", body: JSON.stringify(body) }),
  updateProxy: (id: string, body: Record<string, unknown>) =>
    req<unknown>(`/api/v4/proxies/providers/${id}`, {
      method: "PATCH",
      body: JSON.stringify(body),
    }),
  checkProxyHealth: (id: string, targetUrl?: string) =>
    req<unknown>(`/api/v4/proxies/providers/${id}/health`, {
      method: "POST",
      // The handler extracts Json — an empty `{}` body is required.
      body: JSON.stringify(targetUrl ? { targetUrl } : {}),
    }),
  deleteProxy: (id: string) =>
    req<unknown>(`/api/v4/proxies/providers/${id}`, { method: "DELETE" }),
  stealth: () => req<Record<string, unknown>>("/api/v4/stealth"),

  // Extensions (MV3 ZIP upload).
  extensions: () => req<{ extensions?: unknown[] }>("/api/v4/extensions"),
  uploadExtension: async (file: File) => {
    const form = new FormData();
    form.append("file", file);
    const key = localStorage.getItem("lbap.apiKey");
    const res = await fetch("/api/v4/extensions", {
      method: "POST",
      body: form,
      headers: key ? { "X-Browser-Use-API-Key": key } : undefined,
    });
    if (!res.ok) throw new Error(`extension upload failed: HTTP ${res.status}`);
    return (await res.json()) as unknown;
  },
  setExtensionEnabled: (id: string, enabled: boolean) =>
    req<unknown>(`/api/v4/extensions/${id}`, {
      method: "PATCH",
      body: JSON.stringify({ enabled }),
    }),
  deleteExtension: (id: string) =>
    req<unknown>(`/api/v4/extensions/${id}`, { method: "DELETE" }),

  // Workflows + executions + schedules.
  workflows: () => req<{ workflows?: unknown[] }>("/api/v4/workflows"),
  createWorkflow: (body: Record<string, unknown>) =>
    req<unknown>("/api/v4/workflows", { method: "POST", body: JSON.stringify(body) }),
  executeWorkflow: (id: string, body?: Record<string, unknown>) =>
    req<unknown>(`/api/v4/workflows/${id}/execute`, {
      method: "POST",
      body: JSON.stringify(body ?? {}),
    }),
  executions: () => req<{ executions?: unknown[] }>("/api/v4/executions"),
  resumeExecution: (id: string) =>
    req<unknown>(`/api/v4/executions/${id}/resume`, { method: "POST", body: JSON.stringify({}) }),
  schedules: () => req<{ schedules?: unknown[] }>("/api/v4/schedules"),
  createSchedule: (body: Record<string, unknown>) =>
    req<unknown>("/api/v4/schedules", { method: "POST", body: JSON.stringify(body) }),
  enableSchedule: (id: string, enabled: boolean) =>
    req<unknown>(`/api/v4/schedules/${id}/enable`, {
      method: "POST",
      body: JSON.stringify({ enabled }),
    }),
  deleteSchedule: (id: string) =>
    req<unknown>(`/api/v4/schedules/${id}`, { method: "DELETE" }),

  // Teams + handoff ledger.
  teams: () => req<{ teams?: unknown[] }>("/api/v4/teams"),
  teamHandoffs: (id: string) =>
    req<{ handoffs?: unknown[] }>(`/api/v4/teams/${id}/handoffs`),

  // Integrations catalog/status + webhook CRUD.
  integrations: () => req<{ integrations?: unknown[] }>("/api/v4/integrations"),
  integrationStatus: (provider: string) =>
    req<{ provider?: string; isConnected?: boolean; status?: string }>(
      `/api/v4/integrations/${provider}/status`,
    ),
  disconnectIntegration: (provider: string) =>
    req<unknown>(`/api/v4/integrations/${provider}`, { method: "DELETE" }),
  webhooks: () => req<{ webhooks?: unknown[] }>("/api/v4/webhooks"),
  createWebhook: (body: Record<string, unknown>) =>
    req<unknown>("/api/v4/webhooks", { method: "POST", body: JSON.stringify(body) }),
  updateWebhook: (id: string, body: Record<string, unknown>) =>
    req<unknown>(`/api/v4/webhooks/${id}`, { method: "PATCH", body: JSON.stringify(body) }),
  deleteWebhook: (id: string) =>
    req<unknown>(`/api/v4/webhooks/${id}`, { method: "DELETE" }),

  // Approvals (inline chat cards, D16) + secrets vault metadata (D9).
  approvalsForRun: (runId: string) =>
    req<{ approvals?: unknown[] }>(`/api/v4/approvals?runId=${encodeURIComponent(runId)}`),
  decideApproval: (id: string, grant: boolean) =>
    req<unknown>(`/api/v4/approvals/${id}/${grant ? "grant" : "deny"}`, {
      method: "POST",
      body: JSON.stringify({}),
    }),
  secrets: () => req<{ secrets?: unknown[] }>("/api/v1/secrets"),
  importSecret: (name: string, value: string) =>
    req<unknown>("/api/v1/secrets/import", {
      method: "POST",
      body: JSON.stringify({ name, value }),
    }),
  deleteSecret: (id: string) =>
    req<unknown>(`/api/v1/secrets/${id}`, { method: "DELETE" }),

  // Domain-bound credential fill broker (v2.0.3): the backend reads the
  // secret from the vault and types it into the live page natively — the
  // value never reaches the UI, the LLM or the network log.
  fillCredential: (sessionId: string, secretId: string, selector?: string) =>
    req<unknown>(`/api/v4/sessions/${sessionId}/fill-credential`, {
      method: "POST",
      body: JSON.stringify(selector ? { secretId, selector } : { secretId }),
    }),

  // Zero Data Retention (v1): honest SQLite hygiene status + maintenance.
  zdrStatus: () =>
    req<{ ok?: boolean; zdr?: Record<string, unknown> }>("/api/v1/zdr/status"),
  zdrMaintenance: () =>
    req<{ ok?: boolean; report?: Record<string, unknown> }>("/api/v1/zdr/maintenance", {
      method: "POST",
    }),
};
