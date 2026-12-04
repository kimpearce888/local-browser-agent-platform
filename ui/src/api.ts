/** Typed client for the LBAP /api/v1 surface served by the Rust daemon. */

export interface Healthz {
  status: string;
}

export interface ServerMeta {
  name: string;
  version: string;
  spec: string;
  milestone: string;
  cloud_fallback: boolean;
}

export class ApiClient {
  constructor(private readonly baseUrl: string = "") {}

  async healthz(): Promise<Healthz> {
    return this.getJson<Healthz>("/healthz");
  }

  async meta(): Promise<ServerMeta> {
    return this.getJson<ServerMeta>("/api/v1/meta");
  }

  private async getJson<T>(path: string): Promise<T> {
    const res = await fetch(`${this.baseUrl}${path}`, { headers: { Accept: "application/json" } });
    if (!res.ok) {
      throw new Error(`${path} failed with HTTP ${res.status}`);
    }
    return (await res.json()) as T;
  }
}

/** Render the meta + health snapshot for the skeleton page. */
export function renderStatus(meta: ServerMeta, health: Healthz): string {
  return [
    `${meta.name} v${meta.version}`,
    `spec ${meta.spec} · milestone ${meta.milestone}`,
    `cloud fallback: ${meta.cloud_fallback ? "ENABLED (violation)" : "disabled"}`,
    `healthz: ${health.status}`,
  ].join("\n");
}
