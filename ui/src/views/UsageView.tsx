/** M11-05: Usage — local metric cards. M13-04 (D12): every card is REAL —
 * token totals and cost aggregate from the per-run usage ledger the
 * worker reports (ADR-025); metrics no backend reports yet show an
 * honest "not reported" instead of a placeholder dash. */
import { useEffect, useState } from "react";
import { api } from "../api";

interface RunUsageRow {
  totalInputTokens?: number;
  totalOutputTokens?: number;
  totalCostUsd?: string | number;
  status?: string;
}

function fmtUsd(v: number): string {
  return `$${v.toFixed(4)}`;
}

function usdNumber(v: string | number | undefined): number {
  if (typeof v === "number") return v;
  const parsed = Number.parseFloat(v ?? "0");
  return Number.isFinite(parsed) ? parsed : 0;
}

export default function UsageView() {
  const [runs, setRuns] = useState<RunUsageRow[]>([]);
  useEffect(() => {
    void api
      .runs()
      .then((d) => setRuns((d.runs ?? []) as RunUsageRow[]))
      .catch(() => setRuns([]));
  }, []);
  const completed = runs.filter((r) => r.status === "completed").length;
  const inputTokens = runs.reduce((acc, r) => acc + (r.totalInputTokens ?? 0), 0);
  const outputTokens = runs.reduce((acc, r) => acc + (r.totalOutputTokens ?? 0), 0);
  const totalCost = runs.reduce((acc, r) => acc + usdNumber(r.totalCostUsd), 0);
  // tok/s needs per-step timing + token counts the local servers do not
  // report — an honest gap, never a made-up rate.
  const tokPerSec = "not reported by provider";
  // Browser minutes and proxy bytes are tracked per session/proxy
  // provider, not in the run summary — honest gap for now.
  const cards: Array<[string, string]> = [
    ["Total runs", String(runs.length)],
    ["Completed", String(completed)],
    ["Input tokens", inputTokens > 0 ? inputTokens.toLocaleString() : "0 (not reported)"],
    ["Output tokens", outputTokens > 0 ? outputTokens.toLocaleString() : "0 (not reported)"],
    ["Avg tok/s", tokPerSec],
    ["Browser minutes", "not reported by provider"],
    ["Proxy bytes", "not reported by provider"],
    ["Estimated cost", fmtUsd(totalCost)],
  ];
  return (
    <div className="thin-scroll h-full overflow-y-auto px-6 py-6">
      <h1 className="mb-4 text-[18px] font-semibold">Usage</h1>
      <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-4">
        {cards.map(([label, value]) => (
          <div key={label} className="rounded-2xl border border-hairline p-4">
            <div className="text-[12px] text-muted">{label}</div>
            <div className="mt-1 text-[20px] font-semibold tabular-nums">{value}</div>
          </div>
        ))}
      </div>
      <p className="mt-4 max-w-xl text-[12.5px] leading-relaxed text-muted">
        Token and cost accounting comes from the per-run usage ledger (the
        worker reports real totals; local model servers cost $0.00 — the
        honest number for inference you host yourself). "not reported" means
        the backend does not track that metric yet — never a placeholder
        dash. Per-session cost caps ride the approvals engine.
      </p>
    </div>
  );
}
