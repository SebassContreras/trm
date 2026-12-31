import { useEffect, useState } from "preact/hooks";
import { AlertBanner } from "./components/AlertBanner";
import { WorkspaceList } from "./components/WorkspaceList";
import { useLiveWorkspace } from "./lib/sse";

type NavTab = "agents" | "chat" | "tools" | "settings";
type ThemePreference = "system" | "dark" | "light";

export function App() {
  const { workspace, streamConnected, ackAlert } = useLiveWorkspace();
  const [tab, setTab] = useState<NavTab>("agents");
  const [theme, setTheme] = useState<ThemePreference>("system");

  useEffect(() => {
    const root = document.documentElement;
    if (theme === "system") {
      root.removeAttribute("data-theme");
    } else {
      root.setAttribute("data-theme", theme);
    }
  }, [theme]);

  const cycleTheme = () => {
    setTheme((prev) =>
      prev === "system" ? "dark" : prev === "dark" ? "light" : "system"
    );
  };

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
        <AlertBanner
          alerts={workspace.alerts}
          onAck={(id) => {
            void ackAlert(id);
          }}
        />

        {tab === "agents" && <WorkspaceList workspace={workspace} />}

        {tab === "chat" && (
          <div class="empty-card">
            <h2>Live Agent Chat</h2>
            <p>
              Streaming Claude and agy conversations, safe prompt sending, and agent
              launching arrive in the next slice.
            </p>
          </div>
        )}

        {tab === "tools" && (
          <div class="empty-card">
            <h2>Prompts, Commands & Processes</h2>
            <p>Quick actions and process controls arrive in upcoming mobile slices.</p>
          </div>
        )}

        {tab === "settings" && (
          <div class="empty-card">
            <h2>Settings & Notifications</h2>
            <p>
              Theme is set to <strong>{theme}</strong>. Lock-screen Web Push and daemon
              switching arrive in upcoming slices.
            </p>
          </div>
        )}
      </main>

      <nav class="bottom-nav" aria-label="Primary navigation">
        <div class="bottom-nav-inner">
          <button
            type="button"
            class={`nav-btn ${tab === "agents" ? "active" : ""}`}
            onClick={() => setTab("agents")}
          >
            <span>Agents</span>
            {workspace.alerts.length > 0 && (
              <span class="nav-badge">{workspace.alerts.length}</span>
            )}
          </button>
          <button
            type="button"
            class={`nav-btn ${tab === "chat" ? "active" : ""}`}
            onClick={() => setTab("chat")}
          >
            <span>Chat</span>
          </button>
          <button
            type="button"
            class={`nav-btn ${tab === "tools" ? "active" : ""}`}
            onClick={() => setTab("tools")}
          >
            <span>Tools</span>
          </button>
          <button
            type="button"
            class={`nav-btn ${tab === "settings" ? "active" : ""}`}
            onClick={() => setTab("settings")}
          >
            <span>Settings</span>
          </button>
        </div>
      </nav>
    </div>
  );
}
