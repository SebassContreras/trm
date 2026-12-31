import { useEffect, useState } from "preact/hooks";
import type { SseEvent, WorkspaceSnapshot } from "../types/generated";

const EMPTY_WORKSPACE: WorkspaceSnapshot = {
  daemon_id: "",
  daemon_connected: false,
  daemon_error: null,
  projects: [],
  tabs: [],
  panes: [],
  alerts: [],
};

export interface LiveWorkspaceState {
  workspace: WorkspaceSnapshot;
  streamConnected: boolean;
  ackAlert: (id: number | null) => Promise<void>;
}

export function applyEvent(prev: WorkspaceSnapshot, ev: SseEvent): WorkspaceSnapshot {
  switch (ev.type) {
    case "snapshot":
      return {
        daemon_id: ev.daemon_id,
        daemon_connected: ev.daemon_connected,
        daemon_error: ev.daemon_error,
        projects: ev.projects,
        tabs: ev.tabs,
        panes: ev.panes,
        alerts: ev.alerts,
      };
    case "agent_status":
      return {
        ...prev,
        panes: prev.panes.map((pane) =>
          pane.id === ev.session
            ? {
                ...pane,
                agent: ev.status === "done" ? null : ev.agent,
                agent_status: ev.status === "done" ? null : ev.status,
                status_line: ev.status === "done" ? null : pane.status_line,
                pending_approval:
                  ev.status === "done" || ev.agent !== "claude"
                    ? null
                    : pane.pending_approval,
              }
            : pane
        ),
      };
    case "status_line":
      return {
        ...prev,
        panes: prev.panes.map((pane) =>
          pane.id === ev.session ? { ...pane, status_line: ev.status_line } : pane
        ),
      };
    case "approval_changed":
      return {
        ...prev,
        panes: prev.panes.map((pane) =>
          pane.id === ev.session
            ? { ...pane, pending_approval: ev.approval }
            : pane
        ),
      };
    case "done_alert": {
      const { type: _ignored, ...alert } = ev;
      const deduped = prev.alerts.filter((a) => a.id !== alert.id);
      return { ...prev, alerts: [alert, ...deduped].slice(0, 50) };
    }
    case "alert_acked":
      return {
        ...prev,
        alerts:
          ev.id === null
            ? []
            : prev.alerts.filter((alert) => alert.id !== ev.id),
      };
    case "daemon_status":
      return {
        ...prev,
        daemon_connected: ev.connected,
        daemon_error: ev.error,
        panes: ev.connected
          ? prev.panes
          : prev.panes.map((pane) => ({
              ...pane,
              agent: null,
              agent_status: null,
              status_line: null,
              foreground_cmd: null,
              pending_approval: null,
            })),
      };
    default:
      return prev;
  }
}

function isSseEvent(value: unknown): value is SseEvent {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as { type?: unknown }).type === "string"
  );
}

export function useLiveWorkspace(): LiveWorkspaceState {
  const [workspace, setWorkspace] = useState<WorkspaceSnapshot>(EMPTY_WORKSPACE);
  const [streamConnected, setStreamConnected] = useState(false);

  useEffect(() => {
    let closed = false;
    const source = new EventSource("/api/events");

    source.onopen = () => {
      if (!closed) {
        setStreamConnected(true);
      }
    };

    source.onmessage = (msg) => {
      if (closed) {
        return;
      }
      try {
        const parsed: unknown = JSON.parse(msg.data);
        if (isSseEvent(parsed)) {
          setWorkspace((prev) => applyEvent(prev, parsed));
        }
      } catch {
        // Ignore malformed frames; next snapshot resyncs cleanly.
      }
    };

    source.onerror = () => {
      if (!closed) {
        setStreamConnected(false);
      }
    };

    return () => {
      closed = true;
      source.close();
    };
  }, []);

  const ackAlert = async (id: number | null) => {
    try {
      const res = await fetch("/api/alerts/ack", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id }),
      });
      if (!res.ok) {
        console.warn("Failed to acknowledge alert:", res.status);
      }
    } catch (err) {
      console.warn("Network error acknowledging alert:", err);
    }
  };

  return { workspace, streamConnected, ackAlert };
}
