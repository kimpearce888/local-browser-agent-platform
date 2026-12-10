/**
 * M11-05: Browsers — active & recent Chromium sessions with one-click
 * actions (open live viewer, copy, stop).
 */
import { useCallback, useEffect, useState } from "react";
import { ExternalLink, Square } from "lucide-react";
import { api } from "../api";

interface BrowserRow {
  id?: string;
  sessionId?: string;
  session_id?: string;
  status?: string;
  url?: string;
}

export default function BrowsersView({ toast }: { toast: (m: string) => void }) {
  const [rows, setRows] = useState<BrowserRow[]>([]);
  const load = useCallback(async () => {
    try {
      const doc = await api.browsers();
      setRows((doc.items ?? []) as BrowserRow[]);
    } catch {
      setRows([]);
    }
  }, []);
  useEffect(() => {
    void load();
    const t = setInterval(() => void load(), 4000);
    return () => clearInterval(t);
  }, [load]);
  return (
    <div className="thin-scroll h-full overflow-y-auto px-6 py-6">
      <h1 className="mb-4 text-[18px] font-semibold">Browsers</h1>
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
        {rows.map((r, i) => {
          const id = r.id ?? r.sessionId ?? r.session_id ?? String(i);
          const live = r.status === "active" || r.status === "running";
          return (
            <div key={id} className="rounded-2xl border border-hairline p-4">
              <div className="mb-2 flex items-center gap-2">
                <span className="text-[13px] font-medium">session {id.slice(0, 13)}…</span>
                <span
                  className={`ml-auto rounded-full px-2 py-0.5 text-[11px] ${
                    live ? "bg-emerald-50 text-emerald-700" : "bg-pill text-muted"
                  }`}
                >
                  {r.status ?? "unknown"}
                </span>
              </div>
              <div className="mb-3 text-[11.5px] text-muted">{r.url ?? "no CDP url"}</div>
              <div className="flex gap-2 text-[12px]">
                <a
                  href={api.viewerLiveUrl(id)}
                  target="_blank"
                  rel="noreferrer"
                  className="flex items-center gap-1 rounded-lg border border-hairline px-2.5 py-1.5 font-medium hover:bg-pill"
                >
                  <ExternalLink size={12} /> Live viewer
                </a>
                <button
                  className="flex items-center gap-1 rounded-lg border border-hairline px-2.5 py-1.5 font-medium hover:bg-pill"
                  onClick={() => {
                    void navigator.clipboard.writeText(r.url ?? "");
                    toast("CDP URL copied");
                  }}
                >
                  Copy CDP
                </button>
                {live && (
                  <button
                    className="ml-auto flex items-center gap-1 rounded-lg bg-ink px-2.5 py-1.5 font-medium text-white hover:bg-black"
                    onClick={async () => {
                      try {
                        await api.stopBrowser(id);
                        toast("session stopped");
                        void load();
                      } catch (e) {
                        toast(String(e));
                      }
                    }}
                  >
                    <Square size={11} /> Stop
                  </button>
                )}
              </div>
            </div>
          );
        })}
        {rows.length === 0 && (
          <div className="col-span-full rounded-2xl border border-dashed border-hairline px-6 py-10 text-center text-[13px] text-muted">
            No Chromium sessions yet — launch a run from Home and it appears here.
          </div>
        )}
      </div>
    </div>
  );
}
