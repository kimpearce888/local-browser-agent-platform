/**
 * Live Viewer client (PSD §3.3, M1-09, ADR-019).
 *
 * Connects to `/api/v1/viewer/{session}`, renders screencast frames onto
 * a canvas, and sends ONLY the viewer protocol's messages: input events
 * in CSS coordinates (dispatched server-side only while the human holds
 * the control lease), take/release control, nothing else. The server is
 * the law — this client just renders refusals instead of assuming.
 */

export type Controller = "agent" | "human" | null;

export interface LeaseState {
  controller: Controller;
  viewportLocked: boolean;
}

export type ServerMessage =
  | { kind: "lease"; controller: Controller; viewport_locked?: boolean }
  | { kind: "frame"; frame_id: string; data_base64: string; seq: number; metadata?: unknown }
  | { kind: "lagged"; dropped: number }
  | { kind: "ack"; method: string; session: string }
  | { kind: "error"; message: string };

export type ClientMessage =
  | { kind: "take_control" }
  | { kind: "release" }
  | { kind: "input"; input: HumanInput };

export type HumanInput =
  | { type: "mouse"; event_type: string; x: number; y: number; button?: string; click_count?: number }
  | { type: "key"; event_type: string; key?: string; code?: string; text?: string; modifiers?: number }
  | { type: "wheel"; delta_x: number; delta_y: number; x: number; y: number }
  | { type: "insert_text"; text: string };

const DOM_TYPES: ReadonlySet<string> = new Set(["mousedown", "mouseup", "mousemove", "click"]);

/** Map a DOM PointerEvent to the wire format in CSS coordinates. */
export function mouseEventToInput(el: HTMLElement, ev: PointerEvent): HumanInput {
  const rect = el.getBoundingClientRect();
  const x = Math.round(ev.clientX - rect.left);
  const y = Math.round(ev.clientY - rect.top);
  const event_type = DOM_TYPES.has(ev.type) ? ev.type : "mouseMoved";
  const button = ev.button === 2 ? "right" : ev.button === 1 ? "middle" : "left";
  const click_count = ev.type === "mousedown" || ev.type === "click" ? 1 : undefined;
  return { type: "mouse", event_type, x, y, button, click_count };
}

/** Map a DOM WheelEvent to the wire format (server maps it to mouseWheel). */
export function wheelEventToInput(el: HTMLElement, ev: WheelEvent): HumanInput {
  const rect = el.getBoundingClientRect();
  return {
    type: "wheel",
    delta_x: Math.round(ev.deltaX),
    delta_y: Math.round(ev.deltaY),
    x: Math.round(ev.clientX - rect.left),
    y: Math.round(ev.clientY - rect.top),
  };
}

/** Map a DOM KeyboardEvent to the wire format. */
export function keyboardEventToInput(ev: KeyboardEvent): HumanInput {
  return {
    type: "key",
    event_type: ev.type === "keyup" ? "keyUp" : "keyDown",
    key: ev.key,
    code: ev.code,
    text: ev.key.length === 1 ? ev.key : undefined,
  };
}

/** Human-readable status line for the current lease state. */
export function leaseStatus(state: LeaseState): string {
  if (state.controller === "human") return "You control the browser";
  if (state.controller === "agent") {
    return state.viewportLocked
      ? "Agent driving — viewport locked (read-only; paste still bridges)"
      : "Agent driving";
  }
  return "Idle — nobody controls";
}

export class ViewerClient {
  private ws: WebSocket | null = null;
  private readonly listeners = new Set<(msg: ServerMessage) => void>();

  constructor(private readonly url: string) {}

  onMessage(listener: (msg: ServerMessage) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  connect(): void {
    this.ws = new WebSocket(this.url);
    this.ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(String(ev.data)) as ServerMessage;
        this.listeners.forEach((l) => l(msg));
      } catch {
        this.listeners.forEach((l) =>
          l({ kind: "error", message: "unparseable server message" }),
        );
      }
    };
  }

  send(msg: ClientMessage): void {
    this.ws?.send(JSON.stringify(msg));
  }

  takeControl(): void {
    this.send({ kind: "take_control" });
  }

  release(): void {
    this.send({ kind: "release" });
  }

  close(): void {
    this.ws?.close();
    this.ws = null;
  }
}

/** Draw one screencast frame (base64 JPEG/PNG) onto a canvas. */
export async function drawFrame(canvas: HTMLCanvasElement, dataBase64: string): Promise<void> {
  const binary = atob(dataBase64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  const blob = new Blob([bytes], { type: "image/jpeg" });
  const bitmap = await createImageBitmap(blob);
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
  bitmap.close();
}
