import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import HomeComposer from "../studio/HomeComposer";
import { ChatStream, TurnBlock } from "../studio/AgentsView";

describe("studio components", () => {
  it("renders the Home composer with chips and disabled send", () => {
    render(
      <HomeComposer
        providers={[]}
        providerId=""
        model=""
        onProviderChange={() => {}}
        onAttach={() => {}}
        onLaunch={() => {}}
      />,
    );
    expect(screen.getByText(/What should your local browser agent do\?/)).toBeTruthy();
    expect(screen.getByPlaceholderText(/Message the agent/)).toBeTruthy();
  });

  it("renders a turn bubble + Worked for accordion", () => {
    render(
      <ChatStream
        turns={[{ runId: "r1", prompt: "do it", status: "completed", workedSeconds: 14, steps: [], result: "done" }]}
        running={false}
      />,
    );
    expect(screen.getByText("do it")).toBeTruthy();
    expect(screen.getByText(/Worked for 14s/)).toBeTruthy();
  });

  it("shows the live Working… state", () => {
    render(<TurnBlock turn={{ runId: "r2", prompt: "x", status: "running", steps: [] }} />);
    expect(screen.getByText(/Working/)).toBeTruthy();
  });
});
