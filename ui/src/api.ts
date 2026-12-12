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
  }) =>
    req<{ id: string; sessionId?: string; status?: string }>("/api/v4/runs", {
      method: "POST",
      body: JSON.stringify(payload),
    }),
  runEvents: (runId: string) =>
    req<{ events?: unknown[] }>(`/api/v4/runs/${runId}/events`),
  cancelRun: (runId: string) =>
    req<unknown>(`/api/v4/runs/${runId}`, {
      method: "PATCH",
      body: JSON.stringify({ action: "cancel" }),
    }),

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

  // ---- misc product views
  models: () => req<{ providers?: unknown[] }>("/api/v1/models"),
  diagnostics: () => req<Record<string, unknown>>("/api/v1/diagnostics"),
  profiles: () => req<{ profiles?: unknown[] }>("/api/v1/profiles"),
  runs: () => req<{ runs?: unknown[] }>("/api/v1/runs"),
  meta: () => req<Record<string, unknown>>("/api/v1/meta"),
};
