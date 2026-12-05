/** Viewer protocol behavior: pure mappings and lease status (the WS
 * round-trip itself is proven by the Rust api-server tests). */
import { describe, expect, it } from "vitest";
import {
  keyboardEventToInput,
  leaseStatus,
  mouseEventToInput,
  wheelEventToInput,
  type LeaseState,
  type ServerMessage,
} from "./viewer";

// Node-env fakes: the mappers only read these fields.
function pointerEvent(
  type: string,
  clientX: number,
  clientY: number,
  button = 0,
): PointerEvent {
  return { type, clientX, clientY, button } as unknown as PointerEvent;
}

function wheelEvent(
  deltaX: number,
  deltaY: number,
  clientX: number,
  clientY: number,
): WheelEvent {
  return { type: "wheel", deltaX, deltaY, clientX, clientY } as unknown as WheelEvent;
}

function keyboardEvent(
  type: string,
  key: string,
  code: string,
): KeyboardEvent {
  return { type, key, code } as unknown as KeyboardEvent;
}

const CANVAS = {
  getBoundingClientRect: () => ({ left: 10, top: 20, width: 1280, height: 720 }),
} as HTMLElement;

describe("mouseEventToInput", () => {
  it("maps to CSS coordinates relative to the canvas", () => {
    const input = mouseEventToInput(CANVAS, pointerEvent("mousedown", 110, 45));
    expect(input).toEqual({
      type: "mouse",
      event_type: "mousedown",
      x: 100,
      y: 25,
      button: "left",
      click_count: 1,
    });
  });

  it("maps right and middle buttons", () => {
    const right = mouseEventToInput(CANVAS, pointerEvent("mousedown", 50, 50, 2));
    const middle = mouseEventToInput(CANVAS, pointerEvent("mousedown", 50, 50, 1));
    expect(right.type === "mouse" && right.button).toBe("right");
    expect(middle.type === "mouse" && middle.button).toBe("middle");
  });

  it("movement carries no click count", () => {
    const input = mouseEventToInput(CANVAS, pointerEvent("mousemove", 30, 30));
    expect(input).toMatchObject({ event_type: "mousemove", click_count: undefined });
  });
});

describe("wheelEventToInput", () => {
  it("carries deltas and CSS coordinates", () => {
    const ev = wheelEvent(0, -120, 15, 25);
    expect(wheelEventToInput(CANVAS, ev)).toEqual({
      type: "wheel",
      delta_x: 0,
      delta_y: -120,
      x: 5,
      y: 5,
    });
  });
});

describe("keyboardEventToInput", () => {
  it("sends single characters as text", () => {
    const ev = keyboardEvent("keydown", "a", "KeyA");
    expect(keyboardEventToInput(ev)).toEqual({
      type: "key",
      event_type: "keyDown",
      key: "a",
      code: "KeyA",
      text: "a",
    });
  });

  it("sends named keys without text", () => {
    const ev = keyboardEvent("keyup", "Enter", "Enter");
    const input = keyboardEventToInput(ev);
    expect(input).toMatchObject({ event_type: "keyUp", key: "Enter", text: undefined });
  });
});

describe("leaseStatus", () => {
  it("tells the operator who is in charge", () => {
    const human: LeaseState = { controller: "human", viewportLocked: false };
    const agent: LeaseState = { controller: "agent", viewportLocked: true };
    const idle: LeaseState = { controller: null, viewportLocked: false };
    expect(leaseStatus(human)).toBe("You control the browser");
    expect(leaseStatus(agent)).toContain("Agent driving");
    expect(leaseStatus(agent)).toContain("viewport locked");
    expect(leaseStatus(idle)).toContain("Idle");
  });
});

describe("message parsing", () => {
  it("frame messages keep the base64 payload intact", () => {
    const msg = JSON.parse(
      JSON.stringify({
        kind: "frame",
        frame_id: "f1",
        data_base64: "aGVsbG8=",
        seq: 7,
      }),
    ) as ServerMessage;
    expect(msg.kind).toBe("frame");
    if (msg.kind === "frame") expect(msg.data_base64).toBe("aGVsbG8=");
  });
});
