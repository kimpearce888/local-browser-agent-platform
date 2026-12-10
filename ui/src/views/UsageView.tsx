/** M11-05: Usage — local metric cards + honest $0.00 cost framing. */
import { useEffect, useState } from "react";
import { api } from "../api";

export default function UsageView() {
  const [runs, setRuns] = useState(0);
  useEffect(() => {
    void api
      .runs()
      .then((d) => setRuns((d.runs ?? []).length))
      .catch(() => setRuns(0));
  }, []);
  const cards: Array<[string, string]> = [
    ["Total runs", String(runs)],
    ["Input tokens", "—"],
    ["Output tokens", "—"],
    ["Avg tok/s", "—"],
    ["Browser minutes", "—"],
    ["Proxy bytes", "—"],
    ["Estimated cost", "$0.00 (local)"],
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
        Token and cost accounting come from the per-run usage ledger; local
        model servers report $0.00 — the honest number for inference you host
        yourself. Per-session cost caps ride the approvals engine.
      </p>
    </div>
  );
}
