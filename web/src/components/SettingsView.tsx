import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import { fetchDaemons, fetchUsage, selectDaemon } from "../lib/api";
import type { AgentUsageDto, DaemonListDto } from "../types/generated";

export type ThemePreference = "system" | "dark" | "light";

interface Props {
  daemonId: string;
  theme: ThemePreference;
  onChangeTheme: (theme: ThemePreference) => void;
  alertsEnabled: boolean;
  onToggleAlerts: (enabled: boolean) => void;
  streamConnected: boolean;
  daemonConnected: boolean;
  daemonError: string | null;
}

function formatReset(resetsAt: number | null): string {
  if (resetsAt === null) return "";
  const deltaSec = Math.max(0, resetsAt - Math.floor(Date.now() / 1000));
  const hours = Math.floor(deltaSec / 3600);
  const mins = Math.floor((deltaSec % 3600) / 60);
  if (hours >= 24) {
    const days = Math.floor(hours / 24);
    return `resets in ${days}d ${hours % 24}h`;
  }
  if (hours > 0) {
    return `resets in ${hours}h ${mins}m`;
  }
  return `resets in ${mins}m`;
}

export function SettingsView({
  daemonId,
  theme,
  onChangeTheme,
  alertsEnabled,
  onToggleAlerts,
  streamConnected,
  daemonConnected,
  daemonError,
}: Props) {
  const [daemons, setDaemons] = useState<DaemonListDto | null>(null);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [daemonErr, setDaemonErr] = useState<string | null>(null);

  const [usage, setUsage] = useState<AgentUsageDto[]>([]);
  const [usageLoading, setUsageLoading] = useState(false);
  const [usageErr, setUsageErr] = useState<string | null>(null);

  const daemonsAbortRef = useRef<AbortController | null>(null);
  const daemonsSeqRef = useRef(0);
  const usageAbortRef = useRef<AbortController | null>(null);
  const usageSeqRef = useRef(0);

  const loadDaemons = useCallback(async () => {
    daemonsAbortRef.current?.abort();
    const controller = new AbortController();
    daemonsAbortRef.current = controller;
    const seq = ++daemonsSeqRef.current;

    setDaemonErr(null);
    try {
      const next = await fetchDaemons(controller.signal);
      if (seq !== daemonsSeqRef.current || controller.signal.aborted) return;
      setDaemons(next);
    } catch (err) {
      if (
        seq !== daemonsSeqRef.current ||
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      setDaemonErr(err instanceof Error ? err.message : "Could not load daemons");
    }
  }, []);

  const loadUsage = useCallback(async () => {
    usageAbortRef.current?.abort();
    const controller = new AbortController();
    usageAbortRef.current = controller;
    const seq = ++usageSeqRef.current;

    setUsageLoading(true);
    setUsageErr(null);
    try {
      const next = await fetchUsage(controller.signal);
      if (seq !== usageSeqRef.current || controller.signal.aborted) return;
      setUsage(next);
    } catch (err) {
      if (
        seq !== usageSeqRef.current ||
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      setUsageErr(err instanceof Error ? err.message : "Could not load usage limits");
    } finally {
      if (seq === usageSeqRef.current) {
        setUsageLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void loadDaemons();
    return () => {
      daemonsAbortRef.current?.abort();
    };
  }, [loadDaemons, daemonConnected, daemonId]);

  useEffect(() => {
    if (daemonConnected) {
      void loadUsage();
    } else {
      usageAbortRef.current?.abort();
      setUsage([]);
    }
    return () => {
      usageAbortRef.current?.abort();
    };
  }, [daemonConnected, daemonId, loadUsage]);

  const handleSelectDaemon = async (id: string) => {
    if (switchingId !== null) return;
    setSwitchingId(id);
    setDaemonErr(null);
    try {
      setDaemons(await selectDaemon(id));
    } catch (err) {
      setDaemonErr(err instanceof Error ? err.message : "Could not switch daemon");
    } finally {
      setSwitchingId(null);
    }
  };

  return (
    <section class="tools-stack" aria-label="Settings">
      <article class="tools-card">
        <div class="tools-card-head">
          <strong>Connection status</strong>
          <span
            class={`badge ${streamConnected && daemonConnected ? "tools-status-succeeded" : "tools-status-failed"}`}
          >
            {!streamConnected
              ? "Stream offline"
              : daemonConnected
                ? "Live"
                : "Daemon offline"}
          </span>
        </div>
        <div class="tools-sub">
          SSE stream: {streamConnected ? "connected" : "reconnecting"} · Active node:{" "}
          {daemons?.active_id ?? "local"}
        </div>
        {daemonError && <div class="tools-banner tools-error">{daemonError}</div>}
      </article>

      <article class="tools-card">
        <div class="tools-section-head">
          <div>
            <h3>Daemons</h3>
            <span class="tools-sub">
              Switch between configured nodes (adding SSH nodes is desktop-only).
            </span>
          </div>
          <button
            type="button"
            class="btn-secondary"
            onClick={() => void loadDaemons()}
          >
            Refresh
          </button>
        </div>

        {daemonErr && (
          <div class="tools-banner tools-error" role="alert">
            {daemonErr}
          </div>
        )}

        {daemons && daemons.daemons.length > 0 && (
          <div class="tools-stack">
            {daemons.daemons.map((node) => (
              <div key={node.id} class="daemon-row">
                <div class="tools-run-meta">
                  <strong>{node.name}</strong>
                  <span class="tools-sub">
                    {node.kind} · {node.id}
                    {node.error ? ` · ${node.error}` : ""}
                  </span>
                </div>
                {node.active ? (
                  <span
                    class={`badge ${node.connected ? "tools-status-succeeded" : "tools-status-failed"}`}
                  >
                    {node.connected ? "active" : "offline"}
                  </span>
                ) : (
                  <button
                    type="button"
                    class="btn-secondary"
                    disabled={switchingId !== null}
                    onClick={() => void handleSelectDaemon(node.id)}
                  >
                    {switchingId === node.id ? "Switching..." : "Switch"}
                  </button>
                )}
              </div>
            ))}
          </div>
        )}
      </article>

      <article class="tools-card">
        <div class="tools-section-head">
          <div>
            <h3>Plan usage</h3>
            <span class="tools-sub">Claude &amp; agy account limits on active daemon</span>
          </div>
          <button
            type="button"
            class="btn-secondary"
            disabled={!daemonConnected || usageLoading}
            onClick={() => void loadUsage()}
          >
            {usageLoading ? "..." : "Refresh"}
          </button>
        </div>

        {usageErr && (
          <div class="tools-banner tools-error" role="alert">
            {usageErr}
          </div>
        )}

        {usage.length === 0 ? (
          <div class="tools-sub">
            {usageLoading
              ? "Reading plan limits..."
              : "No agent plan usage reported yet."}
          </div>
        ) : (
          <div class="tools-stack">
            {usage.map((agent) => (
              <div key={agent.agent} class="usage-agent">
                <div class="usage-agent-head">
                  <span class={`agent-tag ${agent.agent}`}>{agent.agent}</span>
                </div>
                {agent.groups.length === 0 ? (
                  <span class="tools-sub">No active limits reported.</span>
                ) : (
                  agent.groups.map((group) => (
                    <div key={`${agent.agent}-${group.name}`} class="usage-group">
                      {group.name && <div class="tools-sub">{group.name}</div>}
                      {group.windows.map((win) => (
                        <div key={`${group.name}-${win.kind}`} class="usage-row">
                          <div class="usage-row-head">
                            <span>{win.kind === "session" ? "Session" : "Weekly"}</span>
                            <span class="tools-sub">
                              {win.remaining_percent}% left
                              {win.resets_at ? ` · ${formatReset(win.resets_at)}` : ""}
                            </span>
                          </div>
                          <div class="usage-bar-track" role="progressbar" aria-valuenow={win.remaining_percent} aria-valuemin={0} aria-valuemax={100}>
                            <div
                              class={`usage-bar-fill ${win.remaining_percent <= 15 ? "usage-low" : ""}`}
                              style={{ width: `${Math.min(100, Math.max(0, win.remaining_percent))}%` }}
                            />
                          </div>
                        </div>
                      ))}
                    </div>
                  ))
                )}
              </div>
            ))}
          </div>
        )}
      </article>

      <article class="tools-card">
        <strong>Appearance</strong>
        <div class="segmented segmented-3" role="radiogroup" aria-label="Theme">
          {(["system", "dark", "light"] as ThemePreference[]).map((opt) => (
            <button
              key={opt}
              type="button"
              role="radio"
              aria-checked={theme === opt}
              class={`seg-btn ${theme === opt ? "active" : ""}`}
              onClick={() => onChangeTheme(opt)}
            >
              {opt === "system" ? "System" : opt === "dark" ? "Dark" : "Light"}
            </button>
          ))}
        </div>
      </article>

      <article class="tools-card">
        <div class="tools-card-head">
          <div class="tools-run-meta">
            <strong>In-app done alerts</strong>
            <span class="tools-sub">
              Show banner when an agent finishes a turn. Lock-screen Web Push arrives in MOB-S5.
            </span>
          </div>
          <button
            type="button"
            class={alertsEnabled ? "btn-primary" : "btn-secondary"}
            aria-pressed={alertsEnabled}
            onClick={() => onToggleAlerts(!alertsEnabled)}
          >
            {alertsEnabled ? "On" : "Off"}
          </button>
        </div>
      </article>
    </section>
  );
}
