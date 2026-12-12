/**
 * M12-03: zero-terminal first-run auto-provisioning overlay.
 *
 * On first launch (desktop shell), the runtime reports
 * `state: "not-provisioned"` until the bundled uv sidecar installs
 * CPython 3.12 + the locked worker env. The overlay polls
 * `/api/v1/runtime/status`, shows the step list in the light-mode
 * design language, starts the bootstrap on mount (only when needed)
 * and disappears when `state === "provisioned"`.
 */
import { useEffect, useState } from "react";

interface RuntimeStatus {
  state: "not-provisioned" | "provisioning" | "provisioned" | "failed";
  steps: Array<{ key: string; status: string; detail?: string }>;
  error?: string | null;
  uv_found: boolean;
}

async function fetchStatus(): Promise<RuntimeStatus | null> {
  try {
    const res = await fetch("/api/v1/runtime/status");
    if (!res.ok) return null;
    return (await res.json()) as RuntimeStatus;
  } catch {
    // Web deployment (no runtime endpoints) or server still booting.
    return null;
  }
}

export default function RuntimeProvisionOverlay() {
  const [status, setStatus] = useState<RuntimeStatus | null>(null);
  const [started, setStarted] = useState(false);

  useEffect(() => {
    let alive = true;
    const tick = async () => {
      const s = await fetchStatus();
      if (!alive || !s) return;
      setStatus(s);
      if (s.state === "not-provisioned" && !started && s.uv_found) {
        setStarted(true);
        fetch("/api/v1/runtime/bootstrap", { method: "POST" }).catch(() => {});
      }
      if (s.state !== "provisioned") {
        setTimeout(tick, s.state === "provisioning" ? 1500 : 4000);
      }
    };
    void tick();
    return () => {
      alive = false;
    };
  }, [started]);

  if (!status || status.state === "provisioned") return null;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-white/92 backdrop-blur-sm">
      <div className="w-full max-w-md rounded-2xl border border-gray-200 bg-white p-8 shadow-sm">
        <h1 className="text-lg font-semibold text-gray-900">Setting up LBAP</h1>
        <p className="mt-1 text-sm text-gray-500">
          Installing the local runtime — standalone Python 3.12 and the
          pinned browser worker. One-time, fully local, nothing phones home.
        </p>
        <ul className="mt-5 space-y-2">
          {status.steps.length === 0 && (
            <li className="text-sm text-gray-400">Starting…</li>
          )}
          {/* M13-02 (D31): a green ✓ ONLY for done steps — the old
              render stamped every step green regardless of status,
              showing "done" for work that was still pending or failed. */}
          {status.steps.map((s) => (
            <li key={s.key} className="flex items-start gap-2 text-sm">
              <span className="mt-0.5" aria-label={`step ${s.key}: ${s.status}`}>
                {s.status === "done" ? (
                  <span className="text-green-600">✓</span>
                ) : s.status === "failed" ? (
                  <span className="text-red-600">✗</span>
                ) : (
                  <span
                    className="inline-block h-3 w-3 animate-spin rounded-full border-2 border-gray-300 border-t-blue-600 align-[-2px]"
                    role="status"
                  />
                )}
              </span>
              <span>
                <span className="font-medium text-gray-800">{s.key}</span>
                {s.detail && (
                  <span className="text-gray-500"> — {s.detail}</span>
                )}
              </span>
            </li>
          ))}
        </ul>
        {status.state === "provisioning" && (
          <div className="mt-5 h-1.5 w-full overflow-hidden rounded-full bg-gray-100">
            <div className="h-full w-1/3 animate-pulse rounded-full bg-blue-600" />
          </div>
        )}
        {status.state === "failed" && (
          <div className="mt-5 rounded-lg border border-red-200 bg-red-50 p-3 text-sm text-red-700">
            {status.error ?? "Provisioning failed."}{" "}
            <button
              className="font-medium underline"
              onClick={() => {
                setStarted(false);
                fetch("/api/v1/runtime/bootstrap", { method: "POST" }).catch(
                  () => {},
                );
              }}
            >
              Retry
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
