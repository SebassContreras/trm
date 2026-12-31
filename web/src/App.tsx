import { useEffect, useRef, useState } from "preact/hooks";
import { AgentLauncher } from "./components/AgentLauncher";
import { AlertBanner } from "./components/AlertBanner";
import { ChatView } from "./components/ChatView";
import { SettingsView, type ThemePreference } from "./components/SettingsView";
import { ToolsView } from "./components/ToolsView";
import { WorkspaceList } from "./components/WorkspaceList";
import { useLiveWorkspace } from "./lib/sse";
import type { PaneDto, TabDto } from "./types/generated";

type NavTab = "agents" | "chat" | "tools" | "settings";

function loadThemePref(): ThemePreference {
  try {
    const raw = window.localStorage.getItem("trm.theme");
    if (raw === "dark" || raw === "light" || raw === "system") return raw;
  } catch {
    // Ignore storage unavailability.
  }
  return "system";
}

function loadAlertsPref(): boolean {
  try {
    return window.localStorage.getItem("trm.alerts") !== "off";
  } catch {
    return true;
  }
}

function readInitialPaneParam(): number | null {
  try {
    const raw = new URLSearchParams(window.location.search).get("pane");
    if (!raw) return null;
    const id = Number(raw);
    return Number.isSafeInteger(id) && id > 0 ? id : null;
  } catch {
    return null;
  }
}

export function App() {
  const { workspace, streamConnected, ackAlert } = useLiveWorkspace();
  const [initialPane] = useState<number | null>(readInitialPaneParam);
  const [tab, setTab] = useState<NavTab>(initialPane !== null ? "chat" : "agents");
  const [theme, setTheme] = useState<ThemePreference>(loadThemePref);
  const [alertsEnabled, setAlertsEnabled] = useState<boolean>(loadAlertsPref);
  const [activePaneId, setActivePaneId] = useState<number | null>(initialPane);
  const [pendingLaunched, setPendingLaunched] = useState<{
    pane: PaneDto;
    tab: TabDto;
  } | null>(null);
  const [launcherProjectId, setLauncherProjectId] = useState<number | null>(null);
  const prevDaemonIdRef = useRef<string>(workspace.daemon_id);

  // Clean `?pane=` from the URL bar once consumed, and open the target pane when a push
  // notification click wakes an existing PWA window (matching daemonId when present).
  const currentDaemonIdRef = useRef<string>(workspace.daemon_id);
  currentDaemonIdRef.current = workspace.daemon_id;

  useEffect(() => {
    if (initialPane !== null) {
      try {
        window.history.replaceState({}, "", "/");
      } catch {
        // Ignore history restrictions.
      }
    }
    const sw = navigator.serviceWorker;
    if (!sw) return;
    const onMessage = (event: MessageEvent) => {
      const msg = event.data as {
        type?: unknown;
        session?: unknown;
        daemonId?: unknown;
      } | null;
      if (
        msg &&
        msg.type === "trm_open_pane" &&
        typeof msg.session === "number" &&
        Number.isSafeInteger(msg.session) &&
        msg.session > 0
      ) {
        const targetDaemon = typeof msg.daemonId === "string" ? msg.daemonId : "";
        if (
          targetDaemon &&
          currentDaemonIdRef.current &&
          targetDaemon !== currentDaemonIdRef.current
        ) {
          setTab("settings");
          return;
        }
        setActivePaneId(msg.session);
        setPendingLaunched(null);
        setLauncherProjectId(null);
        setTab("chat");
      }
    };
    sw.addEventListener("message", onMessage);
    return () => sw.removeEventListener("message", onMessage);
  }, [initialPane]);

  // Clear daemon-scoped selections whenever the active daemon node changes so numeric SQLite
  // IDs from one daemon never silently target a different daemon's pane or project.
  useEffect(() => {
    if (
      prevDaemonIdRef.current &&
      workspace.daemon_id &&
      prevDaemonIdRef.current !== workspace.daemon_id
    ) {
      setActivePaneId(null);
      setPendingLaunched(null);
      setLauncherProjectId(null);
    }
    if (workspace.daemon_id) {
      prevDaemonIdRef.current = workspace.daemon_id;
    }
  }, [workspace.daemon_id]);

  useEffect(() => {
    const root = document.documentElement;
    if (theme === "system") {
      root.removeAttribute("data-theme");
    } else {
      root.setAttribute("data-theme", theme);
    }
    try {
      window.localStorage.setItem("trm.theme", theme);
    } catch {
      // Ignore storage errors.
    }
  }, [theme]);

  const handleToggleAlerts = (next: boolean) => {
    setAlertsEnabled(next);
    try {
      window.localStorage.setItem("trm.alerts", next ? "on" : "off");
    } catch {
      // Ignore storage errors.
    }
  };

  useEffect(() => {
    if (
      pendingLaunched &&
      workspace.panes.some((p) => p.id === pendingLaunched.pane.id)
    ) {
      setPendingLaunched(null);
    }
  }, [pendingLaunched, workspace.panes]);

  const cycleTheme = () => {
    setTheme((prev) =>
      prev === "system" ? "dark" : prev === "dark" ? "light" : "system"
    );
  };

  const openPane = (paneId: number) => {
    setActivePaneId(paneId);
    setPendingLaunched(null);
    setLauncherProjectId(null);
    setTab("chat");
  };

  const activePane =
    activePaneId !== null
      ? workspace.panes.find((p) => p.id === activePaneId) ??
        (pendingLaunched?.pane.id === activePaneId ? pendingLaunched.pane : null)
      : null;
  const activeTabInfo = activePane
    ? workspace.tabs.find((t) => t.id === activePane.tab) ??
      (pendingLaunched?.tab.id === activePane.tab ? pendingLaunched.tab : undefined)
    : undefined;
  const activeProjectInfo = activeTabInfo
    ? workspace.projects.find((p) => p.id === activeTabInfo.project)
    : undefined;

  const waitingPanes = workspace.daemon_connected
    ? workspace.panes.filter(
        (p) =>
          p.running &&
          (p.pending_approval !== null || p.agent_status === "waiting-approval")
      )
    : [];
  const badgeCount = workspace.alerts.length + waitingPanes.length;

  const healthy = streamConnected && workspace.daemon_connected;
  const statusLabel = !streamConnected
    ? "Reconnecting"
    : workspace.daemon_connected
      ? "Live"
      : "Daemon offline";

  return (
    <div class="shell">
      <header class="topbar">
        <div class="brand">
          <img class="brand-mark" src="/icon.svg" alt="" width={24} height={24} />
          <span>trm</span>
        </div>

        <div class="status-pill" role="status" aria-live="polite">
          <span class={`status-dot ${healthy ? "connected" : ""}`} />
          <span>{statusLabel}</span>
        </div>

        <button
          type="button"
          class="icon-btn"
          onClick={cycleTheme}
          aria-label={`Theme: ${theme}`}
        >
          {theme === "system" ? "Auto" : theme === "dark" ? "Dark" : "Light"}
        </button>
      </header>

      <main class="content">
        {alertsEnabled && (
          <AlertBanner
            alerts={workspace.alerts}
            onAck={(id) => {
              void ackAlert(id);
            }}
          />
        )}

        {waitingPanes.length > 0 && (
          <section class="waiting-strip" aria-label="Agents waiting for input">
            {waitingPanes.map((wp) => {
              const actionable = wp.pending_approval !== null;
              return (
                <button
                  key={wp.id}
                  type="button"
                  class={`waiting-item ${actionable ? "waiting-actionable" : ""}`}
                  onClick={() => openPane(wp.id)}
                >
                  <div class="waiting-item-main">
                    <span class="waiting-item-title">
                      {actionable
                        ? `${wp.name}: ${wp.pending_approval?.title}`
                        : `${wp.name} (${wp.agent || "agent"}) waiting on PC`}
                    </span>
                    <span class="waiting-item-sub">
                      {actionable ? "Tap to respond" : "Respond from desktop terminal"}
                    </span>
                  </div>
                  <span class="badge badge-waiting-approval">
                    {actionable ? "Approve" : "PC only"}
                  </span>
                </button>
              );
            })}
          </section>
        )}

        {launcherProjectId !== null ? (
          <AgentLauncher
            projects={workspace.projects}
            initialProjectId={launcherProjectId}
            onClose={() => setLauncherProjectId(null)}
            onLaunched={(res) => {
              setLauncherProjectId(null);
              setPendingLaunched({ pane: res.pane, tab: res.tab });
              setActivePaneId(res.pane.id);
              setTab("chat");
            }}
          />
        ) : tab === "agents" ? (
          <WorkspaceList
            workspace={workspace}
            onSelectPane={openPane}
            onLaunchInProject={(projectId) => setLauncherProjectId(projectId)}
          />
        ) : tab === "chat" ? (
          activePane ? (
            <ChatView
              key={activePane.id}
              pane={activePane}
              daemonConnected={workspace.daemon_connected}
              projectName={activeProjectInfo?.name || "workspace"}
              tabTitle={activeTabInfo?.title || "tab"}
              onBack={() => setTab("agents")}
            />
          ) : (
            <div class="empty-card">
              <h2>Select an agent or shell</h2>
              <p>Tap any pane in the Agents tab to view its live chat or read-only shell output.</p>
            </div>
          )
        ) : tab === "tools" ? (
          <ToolsView
            daemonId={workspace.daemon_id}
            projects={workspace.projects}
            panes={workspace.panes}
            activePaneId={activePaneId}
            daemonConnected={workspace.daemon_connected}
          />
        ) : (
          <SettingsView
            daemonId={workspace.daemon_id}
            theme={theme}
            onChangeTheme={setTheme}
            alertsEnabled={alertsEnabled}
            onToggleAlerts={handleToggleAlerts}
            streamConnected={streamConnected}
            daemonConnected={workspace.daemon_connected}
            daemonError={workspace.daemon_error}
          />
        )}
      </main>

      <nav class="bottom-nav" aria-label="Primary navigation">
        <div class="bottom-nav-inner">
          <button
            type="button"
            class={`nav-btn ${tab === "agents" && launcherProjectId === null ? "active" : ""}`}
            onClick={() => {
              setLauncherProjectId(null);
              setTab("agents");
            }}
          >
            <span>Agents</span>
            {badgeCount > 0 && <span class="nav-badge">{badgeCount}</span>}
          </button>
          <button
            type="button"
            class={`nav-btn ${tab === "chat" && launcherProjectId === null ? "active" : ""}`}
            onClick={() => {
              setLauncherProjectId(null);
              setTab("chat");
            }}
          >
            <span>Chat</span>
          </button>
          <button
            type="button"
            class={`nav-btn ${tab === "tools" && launcherProjectId === null ? "active" : ""}`}
            onClick={() => {
              setLauncherProjectId(null);
              setTab("tools");
            }}
          >
            <span>Tools</span>
          </button>
          <button
            type="button"
            class={`nav-btn ${tab === "settings" && launcherProjectId === null ? "active" : ""}`}
            onClick={() => {
              setLauncherProjectId(null);
              setTab("settings");
            }}
          >
            <span>Settings</span>
          </button>
        </div>
      </nav>
    </div>
  );
}
