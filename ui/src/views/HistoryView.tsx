/** M11-05: History — searchable session/run table, click-to-open. */
import { useEffect, useMemo, useState } from "react";
import { api } from "../api";

export default function HistoryView({
  onOpenSession,
}: {
  onOpenSession: (id: string) => void;
}) {
  const [rows, setRows] = useState<Array<Record<string, unknown>>>([]);
  const [query, setQuery] = useState("");
  useEffect(() => {
    // M13-04 (D34): poll like Browsers/Sidebar (4s) — History used to
    // snapshot once on mount, so finished runs never appeared.
    void api
      .runs()
      .then((d) => setRows((d.runs ?? []) as Array<Record<string, unknown>>))
      .catch(() => setRows([]));
    const timer = setInterval(() => {
      void api
        .runs()
        .then((d) => setRows((d.runs ?? []) as Array<Record<string, unknown>>))
        .catch(() => setRows([]));
    }, 4000);
    return () => clearInterval(timer);
  }, []);
  const filtered = useMemo(
    () =>
      rows.filter((r) =>
        JSON.stringify(r).toLowerCase().includes(query.toLowerCase()),
      ),
    [rows, query],
  );
  return (
    <div className="thin-scroll h-full overflow-y-auto px-6 py-6">
      <h1 className="mb-4 text-[18px] font-semibold">History</h1>
      <input
        aria-label="Search history"
        placeholder="Search runs…"
        className="mb-3 w-72 rounded-xl border border-hairline px-3 py-2 text-[13px] outline-none focus:ring-2 focus:ring-hairline"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
      />
      <div className="overflow-hidden rounded-2xl border border-hairline">
        <table className="w-full text-left text-[12.5px]">
          <thead className="bg-surface text-muted">
            <tr>
              <th className="px-3 py-2 font-medium">Run</th>
              <th className="px-3 py-2 font-medium">Status</th>
              <th className="px-3 py-2 font-medium">Model</th>
              <th className="px-3 py-2 font-medium">Updated</th>
            </tr>
          </thead>
          <tbody>
            {filtered.map((r, i) => (
              <tr
                key={String(r.id ?? i)}
                className="cursor-pointer border-t border-hairline hover:bg-pill/60"
                onClick={() => {
                  const sid = r.sessionId ?? r.session_id;
                  if (typeof sid === "string") onOpenSession(sid);
                }}
              >
                <td className="max-w-0 truncate px-3 py-2 font-medium">
                  {String(r.task ?? r.id ?? "")}
                </td>
                <td className="px-3 py-2">
                  <span className="rounded-full bg-pill px-2 py-0.5 text-[11px] text-muted">
                    {String(r.runStatus ?? r.run_status ?? r.status ?? "")}
                  </span>
                </td>
                <td className="px-3 py-2 text-muted">{String(r.model ?? "")}</td>
                <td className="px-3 py-2 text-muted">{String(r.updatedAt ?? r.updated_at ?? "")}</td>
              </tr>
            ))}
            {filtered.length === 0 && (
              <tr>
                <td colSpan={4} className="px-3 py-6 text-center text-muted">
                  No runs recorded yet.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
