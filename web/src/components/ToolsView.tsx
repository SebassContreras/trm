import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  ApiError,
  createCommand,
  createPrompt,
  deleteCommand,
  deletePrompt,
  fetchCommandRuns,
  fetchCommands,
  fetchProcesses,
  fetchPrompts,
  killCommandRun,
  killProcess,
  runSavedCommand,
  sendSavedPrompt,
} from "../lib/api";
import type {
  CommandRunDto,
  PaneDto,
  ProcessDto,
  ProjectDto,
  SnippetDto,
} from "../types/generated";
import { CronSection } from "./CronSection";

type ToolsSection = "prompts" | "commands" | "crons" | "processes";

interface ToolsViewProps {
  daemonId: string;
  projects: ProjectDto[];
  panes: PaneDto[];
  activePaneId: number | null;
  daemonConnected: boolean;
}

export function ToolsView({
  daemonId,
  projects,
  panes,
  activePaneId,
  daemonConnected,
}: ToolsViewProps) {
  const [section, setSection] = useState<ToolsSection>("prompts");

  return (
    <section class="tools-view" aria-label="Tools">
      <div class="segmented segmented-4" role="tablist" aria-label="Tools sections">
        <button
          type="button"
          role="tab"
          aria-selected={section === "prompts"}
          class={`seg-btn ${section === "prompts" ? "active" : ""}`}
          onClick={() => setSection("prompts")}
        >
          Prompts
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={section === "commands"}
          class={`seg-btn ${section === "commands" ? "active" : ""}`}
          onClick={() => setSection("commands")}
        >
          Commands
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={section === "crons"}
          class={`seg-btn ${section === "crons" ? "active" : ""}`}
          onClick={() => setSection("crons")}
        >
          Crons
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={section === "processes"}
          class={`seg-btn ${section === "processes" ? "active" : ""}`}
          onClick={() => setSection("processes")}
        >
          Processes
        </button>
      </div>

      {section === "prompts" && (
        <PromptsSection
          panes={panes}
          activePaneId={activePaneId}
          daemonConnected={daemonConnected}
        />
      )}
      {section === "commands" && (
        <CommandsSection
          daemonId={daemonId}
          projects={projects}
          daemonConnected={daemonConnected}
        />
      )}
      {section === "crons" && (
        <CronSection
          daemonId={daemonId}
          projects={projects}
          daemonConnected={daemonConnected}
        />
      )}
      {section === "processes" && (
        <ProcessesSection daemonId={daemonId} daemonConnected={daemonConnected} />
      )}
    </section>
  );
}

function PromptsSection({
  panes,
  activePaneId,
  daemonConnected,
}: {
  panes: PaneDto[];
  activePaneId: number | null;
  daemonConnected: boolean;
}) {
  const runningPanes = panes.filter((p) => p.running);
  const [prompts, setPrompts] = useState<SnippetDto[]>([]);
  const [targetId, setTargetId] = useState<number | null>(() => {
    if (activePaneId && runningPanes.some((p) => p.id === activePaneId)) {
      return activePaneId;
    }
    return runningPanes[0]?.id ?? null;
  });
  const [title, setTitle] = useState("");
  const [text, setText] = useState("");
  const [adding, setAdding] = useState(false);
  const [saving, setSaving] = useState(false);
  const [busyId, setBusyId] = useState<number | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<number | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [draftPromptId, setDraftPromptId] = useState<number | null>(null);
  const [draftPreview, setDraftPreview] = useState<string | null>(null);

  useEffect(() => {
    if (targetId !== null && runningPanes.some((p) => p.id === targetId)) {
      return;
    }
    const next =
      (activePaneId && runningPanes.some((p) => p.id === activePaneId)
        ? activePaneId
        : runningPanes[0]?.id) ?? null;
    setTargetId(next);
  }, [activePaneId, runningPanes, targetId]);

  const load = useCallback(async () => {
    try {
      setPrompts(await fetchPrompts());
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not load prompts");
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const handleAdd = async (e: Event) => {
    e.preventDefault();
    if (saving) return;
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const created = await createPrompt(title, text);
      setPrompts((prev) => [...prev, created]);
      setTitle("");
      setText("");
      setAdding(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save prompt");
    } finally {
      setSaving(false);
    }
  };

  const handleSend = async (id: number, force: boolean) => {
    if (targetId === null) {
      setError("Select a running pane first.");
      return;
    }
    setBusyId(id);
    setError(null);
    setNotice(null);
    setDraftPromptId(null);
    setDraftPreview(null);
    try {
      await sendSavedPrompt(id, targetId, force);
      setNotice("Prompt sent.");
    } catch (err) {
      if (err instanceof ApiError && err.code === "draft_detected") {
        setDraftPromptId(id);
        setDraftPreview(err.preview ?? null);
        setError("Target pane has an unsent draft in the input box.");
      } else {
        setError(err instanceof Error ? err.message : "Could not send prompt");
      }
    } finally {
      setBusyId(null);
    }
  };

  const handleDelete = async (id: number) => {
    setBusyId(id);
    setError(null);
    try {
      await deletePrompt(id);
      setPrompts((prev) => prev.filter((p) => p.id !== id));
      setConfirmDeleteId(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not delete prompt");
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div class="tools-stack">
      <div class="tools-bar">
        <label class="field">
          <span>Target pane</span>
          <select
            value={targetId ?? ""}
            onChange={(e) =>
              setTargetId(Number((e.currentTarget as HTMLSelectElement).value) || null)
            }
          >
            {runningPanes.length === 0 ? (
              <option value="">No running panes</option>
            ) : (
              runningPanes.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                  {p.agent ? ` (${p.agent})` : ""}
                </option>
              ))
            )}
          </select>
        </label>
        <button
          type="button"
          class="btn-secondary tools-bar-btn"
          onClick={() => setAdding((v) => !v)}
        >
          {adding ? "Cancel" : "New"}
        </button>
      </div>

      {adding && (
        <form class="launcher-card" onSubmit={(e) => void handleAdd(e)}>
          <label class="field">
            <span>Title</span>
            <input
              type="text"
              value={title}
              onInput={(e) => setTitle((e.currentTarget as HTMLInputElement).value)}
              placeholder="Review diff"
              required
            />
          </label>
          <label class="field">
            <span>Prompt</span>
            <textarea
              rows={3}
              value={text}
              onInput={(e) => setText((e.currentTarget as HTMLTextAreaElement).value)}
              placeholder="Please review the latest changes..."
              required
            />
          </label>
          <button type="submit" class="btn-primary" disabled={saving}>
            {saving ? "Saving..." : "Save prompt"}
          </button>
        </form>
      )}

      {error && (
        <div class="tools-banner tools-error" role="alert">
          <span>{error}</span>
          {draftPromptId !== null && (
            <div class="tools-draft-actions">
              {draftPreview && <code class="tools-preview">{draftPreview}</code>}
              <button
                type="button"
                class="btn-danger"
                disabled={busyId === draftPromptId}
                onClick={() => void handleSend(draftPromptId, true)}
              >
                Send anyway
              </button>
            </div>
          )}
        </div>
      )}
      {notice && (
        <div class="tools-banner tools-ok" role="status">
          {notice}
        </div>
      )}

      {prompts.length === 0 ? (
        <div class="empty-card">
          <h2>No saved prompts</h2>
          <p>Save reusable prompts to send them safely to any running agent.</p>
        </div>
      ) : (
        prompts.map((p) => (
          <article key={p.id} class="tools-card">
            <div class="tools-card-head">
              <strong>{p.title}</strong>
              <div class="tools-card-actions">
                <button
                  type="button"
                  class="btn-primary"
                  disabled={!daemonConnected || targetId === null || busyId === p.id}
                  onClick={() => void handleSend(p.id, false)}
                >
                  Send
                </button>
                <button
                  type="button"
                  class="btn-secondary"
                  disabled={busyId === p.id}
                  onClick={() =>
                    setConfirmDeleteId((cur) => (cur === p.id ? null : p.id))
                  }
                >
                  Delete
                </button>
              </div>
            </div>
            <pre class="tools-snippet">{p.text}</pre>
            {confirmDeleteId === p.id && (
              <div class="tools-confirm">
                <span>Delete &ldquo;{p.title}&rdquo;?</span>
                <div class="tools-card-actions">
                  <button
                    type="button"
                    class="btn-danger"
                    disabled={busyId === p.id}
                    onClick={() => void handleDelete(p.id)}
                  >
                    Confirm delete
                  </button>
                  <button
                    type="button"
                    class="btn-secondary"
                    onClick={() => setConfirmDeleteId(null)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}
          </article>
        ))
      )}
    </div>
  );
}

function CommandsSection({
  daemonId,
  projects,
  daemonConnected,
}: {
  daemonId: string;
  projects: ProjectDto[];
  daemonConnected: boolean;
}) {
  const [commands, setCommands] = useState<SnippetDto[]>([]);
  const [runs, setRuns] = useState<CommandRunDto[]>([]);
  const [projectId, setProjectId] = useState<number | null>(projects[0]?.id ?? null);
  const [title, setTitle] = useState("");
  const [text, setText] = useState("");
  const [adding, setAdding] = useState(false);
  const [saving, setSaving] = useState(false);
  const [busyId, setBusyId] = useState<number | null>(null);
  const [killingRunId, setKillingRunId] = useState<number | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const seqRef = useRef(0);

  useEffect(() => {
    if (projectId !== null && projects.some((p) => p.id === projectId)) {
      return;
    }
    setProjectId(projects[0]?.id ?? null);
  }, [projects, projectId]);

  const loadAll = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++seqRef.current;

    try {
      const [cmds, runList] = await Promise.all([
        fetchCommands(controller.signal),
        fetchCommandRuns(controller.signal),
      ]);
      if (seq !== seqRef.current || controller.signal.aborted) return;
      setCommands(cmds);
      setRuns(runList);
    } catch (err) {
      if (
        seq !== seqRef.current ||
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : "Could not load commands");
    }
  }, []);

  useEffect(() => {
    void loadAll();
    return () => {
      abortRef.current?.abort();
    };
  }, [daemonId, loadAll]);

  const refreshRuns = useCallback(async () => {
    try {
      setRuns(await fetchCommandRuns());
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not refresh runs");
    }
  }, []);

  const hasRunning = runs.some((r) => r.status === "running");
  useEffect(() => {
    if (!hasRunning) return;
    const controller = new AbortController();
    const timer = window.setInterval(() => {
      void fetchCommandRuns(controller.signal)
        .then((next) => {
          if (!controller.signal.aborted) setRuns(next);
        })
        .catch((err) => {
          if (
            controller.signal.aborted ||
            (err instanceof DOMException && err.name === "AbortError")
          ) {
            return;
          }
          setError(err instanceof Error ? err.message : "Could not refresh runs");
        });
    }, 1500);
    return () => {
      controller.abort();
      window.clearInterval(timer);
    };
  }, [hasRunning, daemonId]);

  const handleAdd = async (e: Event) => {
    e.preventDefault();
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      const created = await createCommand(title, text);
      setCommands((prev) => [...prev, created]);
      setTitle("");
      setText("");
      setAdding(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save command");
    } finally {
      setSaving(false);
    }
  };

  const handleRun = async (id: number) => {
    if (projectId === null) {
      setError("Select a project first.");
      return;
    }
    setBusyId(id);
    setError(null);
    try {
      const run = await runSavedCommand(id, projectId);
      setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not run command");
    } finally {
      setBusyId(null);
    }
  };

  const handleDelete = async (id: number) => {
    setBusyId(id);
    setError(null);
    try {
      await deleteCommand(id);
      setCommands((prev) => prev.filter((c) => c.id !== id));
      setConfirmDeleteId(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not delete command");
    } finally {
      setBusyId(null);
    }
  };

  const handleKillRun = async (runId: number) => {
    if (killingRunId !== null) return;
    setKillingRunId(runId);
    setError(null);
    try {
      await killCommandRun(runId);
      setRuns(await fetchCommandRuns());
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not kill run");
    } finally {
      setKillingRunId(null);
    }
  };

  return (
    <div class="tools-stack">
      <div class="tools-bar">
        <label class="field">
          <span>Project</span>
          <select
            value={projectId ?? ""}
            onChange={(e) =>
              setProjectId(Number((e.currentTarget as HTMLSelectElement).value) || null)
            }
          >
            {projects.length === 0 ? (
              <option value="">No projects</option>
            ) : (
              projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))
            )}
          </select>
        </label>
        <button
          type="button"
          class="btn-secondary tools-bar-btn"
          onClick={() => setAdding((v) => !v)}
        >
          {adding ? "Cancel" : "New"}
        </button>
      </div>

      {adding && (
        <form class="launcher-card" onSubmit={(e) => void handleAdd(e)}>
          <label class="field">
            <span>Title</span>
            <input
              type="text"
              value={title}
              onInput={(e) => setTitle((e.currentTarget as HTMLInputElement).value)}
              placeholder="Run tests"
              required
            />
          </label>
          <label class="field">
            <span>Command</span>
            <textarea
              rows={2}
              value={text}
              onInput={(e) => setText((e.currentTarget as HTMLTextAreaElement).value)}
              placeholder="cargo test"
              required
            />
          </label>
          <button type="submit" class="btn-primary" disabled={saving}>
            {saving ? "Saving..." : "Save command"}
          </button>
        </form>
      )}

      {error && (
        <div class="tools-banner tools-error" role="alert">
          {error}
        </div>
      )}

      {commands.length === 0 ? (
        <div class="empty-card">
          <h2>No saved commands</h2>
          <p>Save shell commands to run them in the background of any project.</p>
        </div>
      ) : (
        commands.map((c) => (
          <article key={c.id} class="tools-card">
            <div class="tools-card-head">
              <strong>{c.title}</strong>
              <div class="tools-card-actions">
                <button
                  type="button"
                  class="btn-primary"
                  disabled={!daemonConnected || projectId === null || busyId === c.id}
                  onClick={() => void handleRun(c.id)}
                >
                  Run
                </button>
                <button
                  type="button"
                  class="btn-secondary"
                  disabled={busyId === c.id}
                  onClick={() =>
                    setConfirmDeleteId((cur) => (cur === c.id ? null : c.id))
                  }
                >
                  Delete
                </button>
              </div>
            </div>
            <pre class="tools-snippet">{c.text}</pre>
            {confirmDeleteId === c.id && (
              <div class="tools-confirm">
                <span>Delete &ldquo;{c.title}&rdquo;?</span>
                <div class="tools-card-actions">
                  <button
                    type="button"
                    class="btn-danger"
                    disabled={busyId === c.id}
                    onClick={() => void handleDelete(c.id)}
                  >
                    Confirm delete
                  </button>
                  <button
                    type="button"
                    class="btn-secondary"
                    onClick={() => setConfirmDeleteId(null)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}
          </article>
        ))
      )}

      {runs.length > 0 && (
        <div class="tools-runs">
          <div class="tools-section-head">
            <h3>Recent runs</h3>
            <button
              type="button"
              class="btn-secondary"
              onClick={() => void refreshRuns()}
            >
              Refresh
            </button>
          </div>
          {runs.map((r) => (
            <article key={r.id} class="tools-card">
              <div class="tools-card-head">
                <div class="tools-run-meta">
                  <strong>{r.title}</strong>
                  <span class="tools-sub">
                    {r.project_name}
                    {r.exit_code !== null ? ` · exit ${r.exit_code}` : ""}
                  </span>
                </div>
                <div class="tools-card-actions">
                  <span class={`badge tools-status-${r.status}`}>{r.status}</span>
                  {r.status === "running" && (
                    <button
                      type="button"
                      class="btn-danger"
                      disabled={killingRunId === r.id}
                      onClick={() => void handleKillRun(r.id)}
                    >
                      {killingRunId === r.id ? "Killing..." : "Kill"}
                    </button>
                  )}
                </div>
              </div>
              {r.output && <pre class="tool-detail">{r.output}</pre>}
            </article>
          ))}
        </div>
      )}
    </div>
  );
}

function ProcessesSection({
  daemonId,
  daemonConnected,
}: {
  daemonId: string;
  daemonConnected: boolean;
}) {
  const [processes, setProcesses] = useState<ProcessDto[]>([]);
  const [loading, setLoading] = useState(false);
  const [confirmSession, setConfirmSession] = useState<number | null>(null);
  const [busySession, setBusySession] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const seqRef = useRef(0);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++seqRef.current;

    setLoading(true);
    setError(null);
    try {
      const next = await fetchProcesses(controller.signal);
      if (seq !== seqRef.current || controller.signal.aborted) return;
      setProcesses(next);
    } catch (err) {
      if (
        seq !== seqRef.current ||
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : "Could not load processes");
    } finally {
      if (seq === seqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    if (daemonConnected) {
      void load();
    } else {
      abortRef.current?.abort();
      setProcesses([]);
      setConfirmSession(null);
    }
    return () => {
      abortRef.current?.abort();
    };
  }, [daemonId, daemonConnected, load]);

  const handleKill = async (session: number) => {
    setBusySession(session);
    setError(null);
    try {
      await killProcess("session", session);
      setConfirmSession(null);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not kill process");
    } finally {
      setBusySession(null);
    }
  };

  return (
    <div class="tools-stack">
      <div class="tools-section-head">
        <h3>Active processes</h3>
        <button
          type="button"
          class="btn-secondary"
          disabled={!daemonConnected || loading}
          onClick={() => void load()}
        >
          {loading ? "Loading..." : "Refresh"}
        </button>
      </div>

      {error && (
        <div class="tools-banner tools-error" role="alert">
          {error}
        </div>
      )}

      {processes.length === 0 ? (
        <div class="empty-card">
          <h2>No active processes</h2>
          <p>Running agents and terminals from trm-daemon will appear here.</p>
        </div>
      ) : (
        processes.map((proc) => (
          <article key={proc.session} class="tools-card">
            <div class="tools-card-head">
              <div class="tools-run-meta">
                <strong>
                  {proc.pane_name}
                  {proc.agent ? ` (${proc.agent})` : ""}
                </strong>
                <span class="tools-sub">
                  {proc.project} / {proc.tab} · pid {proc.pid}
                </span>
              </div>
              <div class="tools-card-actions">
                <span class={`badge tools-status-${proc.state}`}>{proc.state}</span>
                <button
                  type="button"
                  class="btn-secondary"
                  disabled={!daemonConnected || busySession === proc.session}
                  onClick={() =>
                    setConfirmSession((cur) =>
                      cur === proc.session ? null : proc.session
                    )
                  }
                >
                  Kill
                </button>
              </div>
            </div>
            {proc.foreground_cmd && (
              <pre class="tools-snippet">{proc.foreground_cmd}</pre>
            )}
            {confirmSession === proc.session && (
              <div class="tools-confirm">
                <span>Kill &ldquo;{proc.pane_name}&rdquo; (pid {proc.pid})?</span>
                <div class="tools-card-actions">
                  <button
                    type="button"
                    class="btn-danger"
                    disabled={!daemonConnected || busySession === proc.session}
                    onClick={() => void handleKill(proc.session)}
                  >
                    Confirm kill
                  </button>
                  <button
                    type="button"
                    class="btn-secondary"
                    onClick={() => setConfirmSession(null)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}
          </article>
        ))
      )}
    </div>
  );
}
