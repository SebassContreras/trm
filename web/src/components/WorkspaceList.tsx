import { useState } from "preact/hooks";
import type { AgentStatus, PaneDto, WorkspaceSnapshot } from "../types/generated";
import { GitStatusCard } from "./GitStatusCard";

interface Props {
  workspace: WorkspaceSnapshot;
  onSelectPane: (paneId: number) => void;
  onLaunchInProject: (projectId: number) => void;
}

function statusBadge(pane: PaneDto): { label: string; cls: string } {
  if (!pane.running) {
    return { label: "stopped", cls: "badge badge-stopped" };
  }
  const status: AgentStatus | null = pane.agent_status;
  if (!status) {
    return { label: "shell", cls: "badge badge-stopped" };
  }
  return { label: status, cls: `badge badge-${status}` };
}

function formatTelemetry(pane: PaneDto): string {
  const parts: string[] = [];
  if (pane.status_line?.model) {
    parts.push(pane.status_line.model);
  }
  if (pane.status_line?.effort) {
    parts.push(pane.status_line.effort);
  }
  if (pane.status_line?.cycle_mode) {
    parts.push(pane.status_line.cycle_mode);
  }
  if (parts.length > 0) {
    return parts.join(" · ");
  }
  return pane.foreground_cmd || (pane.running ? "running" : "stopped");
}

export function WorkspaceList({
  workspace,
  onSelectPane,
  onLaunchInProject,
}: Props) {
  const [selectedProject, setSelectedProject] = useState<number | null>(null);
  const [openGitProject, setOpenGitProject] = useState<number | null>(null);

  if (!workspace.daemon_connected && workspace.projects.length === 0) {
    return (
      <div class="empty-card">
        <h2>Connecting to trm-daemon…</h2>
        <p>{workspace.daemon_error || "Waiting for the local daemon socket."}</p>
      </div>
    );
  }

  if (workspace.projects.length === 0) {
    return (
      <div class="empty-card">
        <h2>No open projects</h2>
        <p>Open a project in trm on your computer to see its tabs and agents here.</p>
      </div>
    );
  }

  const activeSelection =
    selectedProject !== null && workspace.projects.some((p) => p.id === selectedProject)
      ? selectedProject
      : null;

  const visibleProjects =
    activeSelection === null
      ? workspace.projects
      : workspace.projects.filter((p) => p.id === activeSelection);

  return (
    <>
      {workspace.projects.length > 1 && (
        <div class="filter-row" role="tablist" aria-label="Filter by project">
          <button
            type="button"
            class={`chip ${activeSelection === null ? "active" : ""}`}
            onClick={() => setSelectedProject(null)}
          >
            All ({workspace.projects.length})
          </button>
          {workspace.projects.map((project) => (
            <button
              key={project.id}
              type="button"
              class={`chip ${activeSelection === project.id ? "active" : ""}`}
              onClick={() => setSelectedProject(project.id)}
            >
              {project.name}
            </button>
          ))}
        </div>
      )}

      {visibleProjects.map((project) => {
        const tabs = workspace.tabs.filter((t) => t.project === project.id);
        const tabIds = new Set(tabs.map((t) => t.id));
        const projectPanes = workspace.panes.filter((p) => tabIds.has(p.tab));
        const activeAgents = projectPanes.filter((p) => p.agent !== null).length;

        return (
          <article key={project.id} class="project-card">
            <header class="project-head">
              <div>
                <div class="project-name">{project.name}</div>
                <div class="project-count">
                  {activeAgents > 0
                    ? `${activeAgents} agent${activeAgents === 1 ? "" : "s"}`
                    : `${tabs.length} tab${tabs.length === 1 ? "" : "s"}`}
                </div>
              </div>
              <div class="tools-card-actions">
                <button
                  type="button"
                  class={`chip ${openGitProject === project.id ? "active" : ""}`}
                  onClick={() =>
                    setOpenGitProject((cur) => (cur === project.id ? null : project.id))
                  }
                >
                  Git
                </button>
                <button
                  type="button"
                  class="chip active"
                  onClick={() => onLaunchInProject(project.id)}
                >
                  + New agent
                </button>
              </div>
            </header>

            {openGitProject === project.id && (
              <GitStatusCard
                projectId={project.id}
                daemonConnected={workspace.daemon_connected}
              />
            )}

            {tabs.length === 0 ? (
              <div class="tab-group">
                <div class="pane-sub">No open tabs</div>
              </div>
            ) : (
              tabs.map((tab) => {
                const panes = workspace.panes.filter((p) => p.tab === tab.id);
                return (
                  <div key={tab.id} class="tab-group">
                    <div class="tab-title">{tab.title}</div>
                    <div class="pane-list">
                      {panes.map((pane) => {
                        const badge = statusBadge(pane);
                        return (
                          <button
                            key={pane.id}
                            type="button"
                            class="pane-row pane-btn"
                            onClick={() => onSelectPane(pane.id)}
                          >
                            <div class="pane-main">
                              <div class="pane-title">
                                <span>{pane.name}</span>
                                {pane.agent && (
                                  <span class={`agent-tag ${pane.agent}`}>
                                    {pane.agent}
                                  </span>
                                )}
                              </div>
                              <div class="pane-sub">{formatTelemetry(pane)}</div>
                            </div>
                            <span class={badge.cls}>{badge.label}</span>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                );
              })
            )}
          </article>
        );
      })}
    </>
  );
}
