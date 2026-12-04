import { ApiClient, renderStatus } from "./api";

async function bootstrap(): Promise<void> {
  const target = document.getElementById("meta");
  const health = document.getElementById("health");
  if (!target || !health) return;
  const client = new ApiClient();
  try {
    const [meta, h] = await Promise.all([client.meta(), client.healthz()]);
    target.textContent = renderStatus(meta, h);
    health.classList.add(h.status === "ok" ? "ok" : "bad");
  } catch (err) {
    target.textContent = `API server unreachable on this origin: ${String(err)}`;
    health.classList.add("bad");
  }
}

void bootstrap();
