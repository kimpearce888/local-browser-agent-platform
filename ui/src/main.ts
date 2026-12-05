import { ApiClient, renderStatus } from "./api";
import { ViewerClient, drawFrame, leaseStatus, type LeaseState, type ServerMessage } from "./viewer";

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

function wireViewer(): void {
  const section = document.getElementById("viewer");
  const canvas = document.getElementById("viewer-canvas") as HTMLCanvasElement | null;
  const status = document.getElementById("viewer-status");
  const take = document.getElementById("viewer-take") as HTMLButtonElement | null;
  const release = document.getElementById("viewer-release") as HTMLButtonElement | null;
  if (!section || !canvas || !status || !take || !release) return;
  section.hidden = false;

  const session = "local";
  const proto = window.location.protocol === "https:" ? "wss" : "ws";
  const client = new ViewerClient(`${proto}://${window.location.host}/api/v1/viewer/${session}`);

  const applyLease = (state: LeaseState): void => {
    status.textContent = leaseStatus(state);
    take.disabled = state.controller === "human";
    release.disabled = state.controller !== "human";
    // Viewport lock law: pointer input only while the human controls.
    canvas.style.pointerEvents = state.controller === "human" ? "auto" : "none";
    canvas.style.outline = state.controller === "human" ? "2px solid #2b6cb0" : "none";
  };

  client.onMessage((msg: ServerMessage) => {
    if (msg.kind === "lease") {
      applyLease({ controller: msg.controller, viewportLocked: msg.viewport_locked === true });
    } else if (msg.kind === "frame") {
      void drawFrame(canvas, msg.data_base64);
    } else if (msg.kind === "error") {
      status.textContent = `Viewer: ${msg.message}`;
    }
  });

  client.connect();

  canvas.addEventListener("pointerdown", (ev) => {
    ev.preventDefault();
    client.send({ kind: "input", input: mouseHelper(canvas, ev) });
  });
  canvas.addEventListener("pointerup", (ev) => {
    ev.preventDefault();
    client.send({ kind: "input", input: mouseHelper(canvas, ev) });
  });
  canvas.addEventListener("pointermove", (ev) => {
    client.send({ kind: "input", input: mouseHelper(canvas, ev) });
  });
  canvas.addEventListener("wheel", (ev) => {
    ev.preventDefault();
    client.send({ kind: "input", input: wheelHelper(canvas, ev) });
  }, { passive: false });
  canvas.addEventListener("keydown", (ev) => {
    ev.preventDefault();
    client.send({ kind: "input", input: keyHelper(ev) });
  });
  take.addEventListener("click", () => client.takeControl());
  release.addEventListener("click", () => client.release());
}

// Imported helpers (kept as thin aliases for testability).
import { mouseEventToInput as mouseHelper, wheelEventToInput as wheelHelper, keyboardEventToInput as keyHelper } from "./viewer";

void wireViewer();
void bootstrap();
