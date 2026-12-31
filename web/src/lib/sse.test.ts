import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { applyEvent } from "./sse.ts";
import type { PendingApprovalDto, WorkspaceSnapshot } from "../types/generated.ts";

const SAMPLE_APPROVAL: PendingApprovalDto = {
  session: 1,
  agent: "claude",
  kind: "permission",
  fingerprint: "0123456789abcdef",
  title: "Do you want to proceed?",
  body: "cargo test",
  options: [
    { index: 0, label: "Yes", description: null, accepts_text: false },
    { index: 1, label: "No", description: null, accepts_text: false },
  ],
};

function baseSnapshot(): WorkspaceSnapshot {
  return {
    daemon_id: "local",
    daemon_connected: true,
    daemon_error: null,
    projects: [{ id: 1, name: "trm", root: "/repo" }],
    tabs: [{ id: 1, project: 1, title: "main" }],
    panes: [
      {
        id: 1,
        tab: 1,
        name: "claude-1",
        running: true,
        agent: "claude",
        agent_status: "waiting-approval",
        status_line: { model: "Opus", effort: "high", cycle_mode: "standard" },
        foreground_cmd: "claude",
        pending_approval: null,
      },
    ],
    alerts: [],
  };
}

describe("applyEvent", () => {
  it("applies approval_changed and clears it when switching away from claude or done", () => {
    const withApproval = applyEvent(baseSnapshot(), {
      type: "approval_changed",
      session: 1,
      approval: SAMPLE_APPROVAL,
    });
    assert.deepEqual(withApproval.panes[0].pending_approval, SAMPLE_APPROVAL);

    const switchedToAgy = applyEvent(withApproval, {
      type: "agent_status",
      session: 1,
      agent: "agy",
      status: "waiting-approval",
    });
    assert.equal(switchedToAgy.panes[0].agent, "agy");
    assert.equal(switchedToAgy.panes[0].pending_approval, null);

    const finished = applyEvent(withApproval, {
      type: "agent_status",
      session: 1,
      agent: "claude",
      status: "done",
    });
    assert.equal(finished.panes[0].pending_approval, null);
    assert.equal(finished.panes[0].agent, null);
  });

  it("clears stale approvals and live agent telemetry when daemon disconnects", () => {
    const withApproval = applyEvent(baseSnapshot(), {
      type: "approval_changed",
      session: 1,
      approval: SAMPLE_APPROVAL,
    });
    const offline = applyEvent(withApproval, {
      type: "daemon_status",
      connected: false,
      error: "trm-daemon disconnected",
    });
    assert.equal(offline.daemon_connected, false);
    assert.equal(offline.panes[0].pending_approval, null);
    assert.equal(offline.panes[0].agent, null);
    assert.equal(offline.panes[0].agent_status, null);
    assert.equal(offline.panes[0].status_line, null);
    assert.equal(offline.panes[0].foreground_cmd, null);
  });
});
