/**
 * M11-04: the Home view — a minimal centered prompt composer with
 * quick-start chips; launching a prompt creates the session and drops
 * the user straight into the 3-pane studio.
 *
 * M11 audit: the composer carries a REAL provider/model dropdown and a
 * REAL paperclip — attaching creates (or reuses) the draft session and
 * uploads the file into that session's workspace before the run.
 */
import { useRef, useState } from "react";
import { ArrowUp, ChevronRight, Globe, Paperclip } from "lucide-react";
import type { ProviderRow } from "../api";

const CHIPS = [
  "Open the fixture page and finish",
  "Collect the top 5 headlines into a markdown file",
  "Fill the demo form and save the receipt",
  "Summarize the page into MEMORY.md",
];

export default function HomeComposer({
  providers,
  providerId,
  model,
  onProviderChange,
  onAttach,
  onLaunch,
}: {
  providers: ProviderRow[];
  providerId: string;
  model: string;
  onProviderChange: (providerId: string, model: string) => void;
  onAttach: (file: File) => Promise<void> | void;
  onLaunch: (task: string) => Promise<void> | void;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [attachBusy, setAttachBusy] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const attachInputRef = useRef<HTMLInputElement>(null);
  const ready = providers.length > 0;
  const provider = providers.find((p) => p.id === providerId);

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

  const attach = async (file: File) => {
    if (attachBusy) return;
    setAttachBusy(true);
    try {
      await onAttach(file);
    } finally {
      setAttachBusy(false);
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
            <button
              aria-label="Attach file"
              className="rounded-md p-1.5 text-muted hover:bg-pill hover:text-ink disabled:opacity-60"
              disabled={attachBusy}
              onClick={() => attachInputRef.current?.click()}
            >
              <Paperclip size={15} />
            </button>
            <input
              ref={attachInputRef}
              type="file"
              className="hidden"
              onChange={(e) => {
                const f = e.target.files?.[0];
                e.target.value = "";
                if (f) void attach(f);
              }}
            />
            <div className="relative">
              <button
                className="flex items-center gap-1.5 rounded-lg px-2 py-1.5 hover:bg-pill"
                onClick={() => setPickerOpen((v) => !v)}
              >
                <Globe size={13} className="text-muted" />
                <span className="font-medium">{model || provider?.name || "model"}</span>
                <ChevronRight size={12} className={`rotate-90 ${pickerOpen ? "rotate-[270deg]" : ""}`} />
              </button>
              {pickerOpen && (
                <div className="absolute bottom-full left-0 z-20 mb-1 w-72 rounded-xl border border-hairline bg-white p-2 shadow-lg">
                  {providers.length === 0 && (
                    <div className="px-2 py-1.5 text-[12px] text-muted">
                      No providers yet — add one in Configuration.
                    </div>
                  )}
                  {providers.map((p) => (
                    <div key={p.id} className="mb-1">
                      <div className="px-2 py-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
                        {p.name}
                      </div>
                      {(p.models ?? []).map((m) => (
                        <button
                          key={m}
                          className={`block w-full rounded-md px-2 py-1.5 text-left text-[12.5px] hover:bg-pill ${
                            m === model && p.id === providerId ? "bg-pill font-medium" : ""
                          }`}
                          onClick={() => {
                            onProviderChange(p.id, m);
                            setPickerOpen(false);
                          }}
                        >
                          {m}
                        </button>
                      ))}
                    </div>
                  ))}
                </div>
              )}
            </div>
            <span className="hidden rounded-full bg-pill px-2.5 py-1 text-[11.5px] text-muted sm:inline">
              {ready ? "local providers ready" : "no providers yet — add one in Configuration"}
            </span>
            <button
              aria-label="Send"
              className={`ml-auto grid h-9 w-9 place-items-center rounded-full ${
                text.trim() && !busy ? "bg-ink text-white hover:bg-black" : "bg-pill text-muted"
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
