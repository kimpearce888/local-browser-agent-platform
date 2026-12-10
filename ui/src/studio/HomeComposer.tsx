/**
 * M11-04: the Home view — a minimal centered prompt composer with
 * quick-start chips; launching a prompt creates the session and drops
 * the user straight into the 3-pane studio.
 */
import { useState } from "react";
import { ArrowUp } from "lucide-react";
import type { ProviderRow } from "../api";

const CHIPS = [
  "Open the fixture page and finish",
  "Collect the top 5 headlines into a markdown file",
  "Fill the demo form and save the receipt",
  "Summarize the page into MEMORY.md",
];

export default function HomeComposer({
  providers,
  onLaunch,
}: {
  providers: ProviderRow[];
  onLaunch: (task: string) => Promise<void> | void;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const ready = providers.length > 0;

  const launch = async () => {
    const task = text.trim();
    if (!task || busy) return;
    setBusy(true);
    try {
      await onLaunch(task);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="grid h-full place-items-center bg-canvas px-6">
      <div className="w-full max-w-2xl">
        <div className="mb-2 flex items-center justify-center gap-2">
          <div className="grid h-9 w-9 place-items-center rounded-full border border-ink text-[13px] font-bold">
            BU
          </div>
          <span className="text-[15px] font-semibold tracking-tight">
            Local Browser Agent Platform
          </span>
        </div>
        <h1 className="mb-6 text-center text-[22px] font-semibold tracking-tight">
          What should your local browser agent do?
        </h1>
        <div className="rounded-2xl border border-hairline shadow-sm">
          <textarea
            aria-label="Prompt composer"
            placeholder="Message the agent…"
            rows={3}
            className="thin-scroll block w-full resize-none rounded-t-2xl bg-transparent px-4 py-3.5 text-[14px] outline-none placeholder:text-muted"
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void launch();
              }
            }}
          />
          <div className="flex items-center gap-2 px-3 pb-3 pt-1 text-[12.5px]">
            <span className="rounded-full bg-pill px-2.5 py-1 text-[11.5px] text-muted">
              {ready ? "local providers ready" : "no providers yet — add one in Configuration"}
            </span>
            <button
              aria-label="Send"
              className={`ml-auto grid h-9 w-9 place-items-center rounded-full ${
                text.trim() && !busy
                  ? "bg-ink text-white hover:bg-black"
                  : "bg-pill text-muted"
              }`}
              onClick={() => void launch()}
            >
              <ArrowUp size={16} />
            </button>
          </div>
        </div>
        <div className="mt-4 flex flex-wrap justify-center gap-2">
          {CHIPS.map((chip) => (
            <button
              key={chip}
              className="rounded-full border border-hairline px-3 py-1.5 text-[12.5px] text-ink/80 hover:bg-pill"
              onClick={() => setText(chip)}
            >
              {chip}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}
