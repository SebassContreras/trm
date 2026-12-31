import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  fetchDaemons,
  fetchPushConfig,
  fetchUsage,
  selectDaemon,
  subscribePush,
  unsubscribePush,
} from "../lib/api";
import type { AgentUsageDto, DaemonListDto } from "../types/generated";

function base64UrlToBytes(b64: string): Uint8Array<ArrayBuffer> {
  const padded = b64 + "=".repeat((4 - (b64.length % 4)) % 4);
  const std = padded.replace(/-/g, "+").replace(/_/g, "/");
  const raw = window.atob(std);
  const buf = new ArrayBuffer(raw.length);
  const bytes = new Uint8Array(buf);
  for (let i = 0; i < raw.length; i++) {
    bytes[i] = raw.charCodeAt(i);
  }
  return bytes;
}

function bytesToBase64Url(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (let i = 0; i < bytes.length; i++) {
    bin += String.fromCharCode(bytes[i]);
  }
  return window.btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function detectIosNeedsHomeScreen(): boolean {
  try {
    const ua = navigator.userAgent || "";
    const isIos =
      /iPhone|iPad|iPod/i.test(ua) ||
      (/Macintosh/i.test(ua) && (navigator.maxTouchPoints ?? 0) > 1);
    const standalone =
      window.matchMedia?.("(display-mode: standalone)").matches ||
      (navigator as unknown as { standalone?: boolean }).standalone === true;
    return isIos && !standalone;
  } catch {
    return false;
  }
}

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

  const pushSupported =
    typeof window !== "undefined" &&
    "serviceWorker" in navigator &&
    "PushManager" in window &&
    "Notification" in window;
  const iosNeedsHomeScreen = detectIosNeedsHomeScreen();
  const [pushSubscribed, setPushSubscribed] = useState(false);
  const [pushServerEnabled, setPushServerEnabled] = useState(true);
  const [pushBusy, setPushBusy] = useState(false);
  const [pushStatus, setPushStatus] = useState<string | null>(null);
  const [pushErr, setPushErr] = useState<string | null>(null);

  useEffect(() => {
    if (!pushSupported) return;
    const controller = new AbortController();
    void (async () => {
      try {
        const [cfg, reg] = await Promise.all([
          fetchPushConfig(controller.signal),
          navigator.serviceWorker.getRegistration(),
        ]);
        if (controller.signal.aborted) return;
        setPushServerEnabled(cfg.enabled);
        if (!cfg.enabled || !reg) {
          setPushSubscribed(false);
          return;
        }
        const sub = await reg.pushManager.getSubscription();
        if (controller.signal.aborted) return;
        if (!sub) {
          setPushSubscribed(false);
          return;
        }
        // If server cleared subscriptions (e.g. 410 Gone) or rotated VAPID keys, reconcile cleanly.
        const appKeyBuf = sub.options?.applicationServerKey;
        const keyMatches =
          !appKeyBuf || bytesToBase64Url(appKeyBuf) === cfg.vapid_public_key;
        setPushSubscribed(cfg.subscription_count > 0 && keyMatches);
      } catch (err) {
        if (
          controller.signal.aborted ||
          (err instanceof DOMException && err.name === "AbortError")
        ) {
          return;
        }
        setPushErr(err instanceof Error ? err.message : "Could not check push status");
      }
    })();
    return () => {
      controller.abort();
    };
  }, [pushSupported]);

  const handleTogglePush = async () => {
    if (!pushSupported || pushBusy) return;
    setPushBusy(true);
    setPushErr(null);
    setPushStatus(null);
    try {
      const reg = await navigator.serviceWorker.getRegistration();
      if (!reg) {
        throw new Error("Service worker is not active. Reload the PWA and try again.");
      }
      const existing = await reg.pushManager.getSubscription();
      if (existing && pushSubscribed) {
        // Remove on server first so failures never leave an orphaned server entry.
        await unsubscribePush(existing.endpoint);
        const unsubscribed = await existing.unsubscribe();
        if (!unsubscribed) {
          setPushSubscribed(false);
          throw new Error(
            "Removed from server, but the browser kept its local subscription; reload to retry."
          );
        }
        setPushSubscribed(false);
        setPushStatus("Lock-screen notifications disabled on this device.");
        return;
      }
      if (existing) {
        // Stale local subscription (e.g. after 410 Gone or VAPID rotation); replace cleanly.
        await existing.unsubscribe().catch(() => {});
      }
      const cfg = await fetchPushConfig();
      setPushServerEnabled(cfg.enabled);
      if (!cfg.enabled || !cfg.vapid_public_key) {
        throw new Error("Web Push is currently disabled on trm-web.");
      }
      const perm = await Notification.requestPermission();
      if (perm !== "granted") {
        setPushErr("Notification permission was not granted.");
        return;
      }
      const sub = await reg.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: base64UrlToBytes(cfg.vapid_public_key),
      });
      try {
        const p256dhBuf = sub.getKey("p256dh");
        const authBuf = sub.getKey("auth");
        if (!p256dhBuf || !authBuf) {
          throw new Error("Browser did not provide push encryption keys.");
        }
        await subscribePush({
          endpoint: sub.endpoint,
          p256dh: bytesToBase64Url(p256dhBuf),
          auth: bytesToBase64Url(authBuf),
        });
      } catch (innerErr) {
        await sub.unsubscribe().catch(() => {});
        throw innerErr;
      }
      setPushSubscribed(true);
      setPushStatus("Lock-screen push notifications enabled.");
    } catch (err) {
      setPushErr(err instanceof Error ? err.message : "Could not update push subscription");
    } finally {
      setPushBusy(false);
    }
  };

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
            <strong>Lock-screen Web Push</strong>
            <span class="tools-sub">
              Minimal metadata alerts (project, agent, state only — no chat text) on done and
              approval requests.
            </span>
          </div>
          {pushSupported && !iosNeedsHomeScreen && pushServerEnabled && (
            <button
              type="button"
              class={pushSubscribed ? "btn-primary" : "btn-secondary"}
              disabled={pushBusy}
              aria-pressed={pushSubscribed}
              onClick={() => void handleTogglePush()}
            >
              {pushBusy ? "..." : pushSubscribed ? "On" : "Off"}
            </button>
          )}
        </div>
        {iosNeedsHomeScreen ? (
          <div class="tools-sub">
            On iPhone/iPad, tap <strong>Share → Add to Home Screen</strong> and open trm from the
            Home Screen to enable lock-screen push notifications.
          </div>
        ) : !pushServerEnabled ? (
          <div class="tools-sub">Web Push is disabled on this trm-web server.</div>
        ) : !pushSupported ? (
          <div class="tools-sub">Web Push is not available in this browser context.</div>
        ) : null}
        {pushErr && (
          <div class="tools-banner tools-error" role="alert">
            {pushErr}
          </div>
        )}
        {pushStatus && (
          <div class="tools-banner tools-ok" role="status">
            {pushStatus}
          </div>
        )}
      </article>

      <article class="tools-card">
        <div class="tools-card-head">
          <div class="tools-run-meta">
            <strong>In-app done alerts</strong>
            <span class="tools-sub">Show banner when an agent finishes a turn while open.</span>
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
