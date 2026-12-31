import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  createCron,
  deleteCron,
  fetchCronRuns,
  fetchCrons,
  runCron,
  toggleCron,
  updateCron,
} from "../lib/api";
import type {
  CronCommandDto,
  CronJobDto,
  CronMode,
  CronRunDto,
  PermissionMode,
  ProjectDto,
} from "../types/generated";

interface Props {
  daemonId: string;
  projects: ProjectDto[];
  daemonConnected: boolean;
}

type RunnerKind = "shell" | "claude" | "agy" | "opencode";

interface FormState {
  editingId: number | null;
  project: string; // "" for global, otherwise numeric id
  name: string;
  schedule: string;
  mode: CronMode;
  runner: RunnerKind;
  body: string;
  sudo: boolean;
  model: string | null;
  effort: string | null;
  permission: PermissionMode;
}

const EMPTY_FORM: FormState = {
  editingId: null,
  project: "",
  name: "",
  schedule: "every 30m",
  mode: "background",
  runner: "shell",
  body: "",
  sudo: false,
  model: null,
  effort: null,
  permission: "standard",
};

const ALL_PERMISSION_LABELS: Record<PermissionMode, string> = {
  standard: "Standard",
  auto: "Auto",
  "accept-edits": "Accept edits",
  plan: "Plan",
  "dont-ask": "Don't ask",
};

function allowedPermissions(runner: RunnerKind, mode: CronMode): PermissionMode[] {
  if (runner === "claude") {
    return ["standard", "auto", "accept-edits", "plan", "dont-ask"];
  }
  if (runner === "agy") {
    return ["standard", "auto", "accept-edits", "plan"];
  }
  if (runner === "opencode") {
    return mode === "background" ? ["standard", "auto", "plan"] : ["standard", "auto"];
  }
  return ["standard"];
}

function formatEpoch(sec: number | null): string {
  if (sec === null) return "Paused";
  try {
    return new Date(sec * 1000).toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return String(sec);
  }
}

function summarizeCommand(cmd: CronCommandDto): string {
  if (cmd.kind === "shell") {
    return cmd.sudo ? `sudo ${cmd.command}` : cmd.command;
  }
  return `[${cmd.agent}] ${cmd.prompt}`;
}

export function CronSection({ daemonId, projects, daemonConnected }: Props) {
  const [timezone, setTimezone] = useState("UTC");
  const [jobs, setJobs] = useState<CronJobDto[]>([]);
  const [runs, setRuns] = useState<CronRunDto[]>([]);
  const [showForm, setShowForm] = useState(false);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [saving, setSaving] = useState(false);
  const [busyId, setBusyId] = useState<number | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<number | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const seqRef = useRef(0);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++seqRef.current;

    setError(null);
    try {
      const [overview, recentRuns] = await Promise.all([
        fetchCrons(controller.signal),
        fetchCronRuns(undefined, 15, controller.signal),
      ]);
      if (seq !== seqRef.current || controller.signal.aborted) return;
      setTimezone(overview.timezone);
      setJobs(overview.jobs);
      setRuns(recentRuns);
    } catch (err) {
      if (
        seq !== seqRef.current ||
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      setError(err instanceof Error ? err.message : "Could not load cron jobs");
    }
  }, []);

  useEffect(() => {
    if (daemonConnected) {
      void load();
    } else {
      abortRef.current?.abort();
      setJobs([]);
      setRuns([]);
      setConfirmDeleteId(null);
    }
    return () => {
      abortRef.current?.abort();
    };
  }, [daemonId, daemonConnected, load]);

  const projectName = (id: number | null): string => {
    if (id === null) return "Global";
    return projects.find((p) => p.id === id)?.name ?? `project-${id}`;
  };

  const startCreate = () => {
    setForm({
      ...EMPTY_FORM,
      project: projects[0] ? String(projects[0].id) : "",
    });
    setShowForm(true);
    setError(null);
    setNotice(null);
  };

  const startEdit = (job: CronJobDto) => {
    const runner: RunnerKind =
      job.command.kind === "shell"
        ? "shell"
        : job.command.agent === "agy"
          ? "agy"
          : job.command.agent === "opencode"
            ? "opencode"
            : "claude";
    const body =
      job.command.kind === "shell" ? job.command.command : job.command.prompt;
    const sudo = job.command.kind === "shell" ? Boolean(job.command.sudo) : false;
    const model = job.command.kind === "agent" ? (job.command.model ?? null) : null;
    const effort = job.command.kind === "agent" ? (job.command.effort ?? null) : null;
    const permission: PermissionMode =
      job.command.kind === "agent" && job.command.permission
        ? job.command.permission
        : "standard";
    setForm({
      editingId: job.id,
      project: job.project === null ? "" : String(job.project),
      name: job.name,
      schedule: job.schedule,
      mode: job.mode,
      runner,
      body,
      sudo,
      model,
      effort,
      permission,
    });
    setShowForm(true);
    setError(null);
    setNotice(null);
  };

  const handleSubmit = async (e: Event) => {
    e.preventDefault();
    if (saving) return;
    setSaving(true);
    setError(null);
    setNotice(null);
    const isGlobal = form.project === "";
    const mode: CronMode = isGlobal ? "background" : form.mode;
    const validPerms = allowedPermissions(form.runner, mode);
    const permission: PermissionMode = validPerms.includes(form.permission)
      ? form.permission
      : "standard";
    const command: CronCommandDto =
      form.runner === "shell"
        ? { kind: "shell", command: form.body, sudo: form.sudo }
        : {
            kind: "agent",
            agent: form.runner,
            prompt: form.body,
            model: form.model,
            effort: form.effort,
            permission,
          };
    try {
      if (form.editingId !== null) {
        const updated = await updateCron(form.editingId, {
          name: form.name,
          schedule: form.schedule,
          mode,
          command,
        });
        setJobs((prev) => prev.map((j) => (j.id === updated.id ? updated : j)));
        setNotice(`Updated "${updated.name}".`);
      } else {
        const created = await createCron({
          project: isGlobal ? null : Number(form.project),
          name: form.name,
          schedule: form.schedule,
          mode,
          command,
        });
        setJobs((prev) => [...prev, created]);
        setNotice(`Created "${created.name}".`);
      }
      setShowForm(false);
      setForm(EMPTY_FORM);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save cron job");
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (job: CronJobDto) => {
    setBusyId(job.id);
    setError(null);
    try {
      const updated = await toggleCron(job.id, !job.enabled);
      setJobs((prev) => prev.map((j) => (j.id === updated.id ? updated : j)));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not toggle job");
    } finally {
      setBusyId(null);
    }
  };

  const handleRunNow = async (job: CronJobDto) => {
    setBusyId(job.id);
    setError(null);
    setNotice(null);
    try {
      await runCron(job.id);
      setNotice(`Triggered "${job.name}".`);
      setRuns(await fetchCronRuns(undefined, 15));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not trigger job");
    } finally {
      setBusyId(null);
    }
  };

  const handleDelete = async (id: number) => {
    setBusyId(id);
    setError(null);
    try {
      await deleteCron(id);
      setJobs((prev) => prev.filter((j) => j.id !== id));
      setConfirmDeleteId(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not delete job");
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div class="tools-stack">
      <div class="tools-section-head">
        <div>
          <h3>Scheduled jobs</h3>
          <span class="tools-sub">Timezone: {timezone}</span>
        </div>
        <div class="tools-card-actions">
          <button
            type="button"
            class="btn-secondary"
            disabled={!daemonConnected}
            onClick={() => void load()}
          >
            Refresh
          </button>
          <button
            type="button"
            class="btn-primary"
            disabled={!daemonConnected}
            onClick={() => (showForm ? setShowForm(false) : startCreate())}
          >
            {showForm ? "Cancel" : "New"}
          </button>
        </div>
      </div>

      {showForm && (
        <form class="launcher-card" onSubmit={(e) => void handleSubmit(e)}>
          <div class="field-row">
            <label class="field">
              <span>Scope</span>
              <select
                value={form.project}
                disabled={form.editingId !== null}
                onChange={(e) => {
                  const val = (e.currentTarget as HTMLSelectElement).value;
                  setForm((f) => ({
                    ...f,
                    project: val,
                    mode: val === "" ? "background" : f.mode,
                  }));
                }}
              >
                <option value="">Global ($HOME)</option>
                {projects.map((p) => (
                  <option key={p.id} value={String(p.id)}>
                    {p.name}
                  </option>
                ))}
              </select>
            </label>
            <label class="field">
              <span>Mode</span>
              <select
                value={form.project === "" ? "background" : form.mode}
                disabled={form.project === ""}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    mode: (e.currentTarget as HTMLSelectElement).value as CronMode,
                  }))
                }
              >
                <option value="background">Background</option>
                <option value="persistent-pane">Persistent pane</option>
              </select>
            </label>
          </div>

          <label class="field">
            <span>Name</span>
            <input
              type="text"
              value={form.name}
              onInput={(e) =>
                setForm((f) => ({
                  ...f,
                  name: (e.currentTarget as HTMLInputElement).value,
                }))
              }
              placeholder="Nightly tests"
              required
            />
          </label>

          <label class="field">
            <span>Schedule</span>
            <input
              type="text"
              value={form.schedule}
              onInput={(e) =>
                setForm((f) => ({
                  ...f,
                  schedule: (e.currentTarget as HTMLInputElement).value,
                }))
              }
              placeholder="every 30m | daily 09:00 | weekly mon 08:30"
              required
            />
          </label>

          <div class="field-row">
            <label class="field">
              <span>Runner</span>
              <select
                value={form.runner}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    runner: (e.currentTarget as HTMLSelectElement).value as RunnerKind,
                  }))
                }
              >
                <option value="shell">Shell</option>
                <option value="claude">Claude</option>
                <option value="agy">agy</option>
                <option value="opencode">OpenCode</option>
              </select>
            </label>
            {form.runner !== "shell" && (
              <label class="field">
                <span>Permission</span>
                <select
                  value={
                    allowedPermissions(
                      form.runner,
                      form.project === "" ? "background" : form.mode
                    ).includes(form.permission)
                      ? form.permission
                      : "standard"
                  }
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      permission: (e.currentTarget as HTMLSelectElement)
                        .value as PermissionMode,
                    }))
                  }
                >
                  {allowedPermissions(
                    form.runner,
                    form.project === "" ? "background" : form.mode
                  ).map((perm) => (
                    <option key={perm} value={perm}>
                      {ALL_PERMISSION_LABELS[perm]}
                    </option>
                  ))}
                </select>
              </label>
            )}
          </div>

          <label class="field">
            <span>{form.runner === "shell" ? "Command" : "Prompt"}</span>
            <textarea
              rows={3}
              value={form.body}
              onInput={(e) =>
                setForm((f) => ({
                  ...f,
                  body: (e.currentTarget as HTMLTextAreaElement).value,
                }))
              }
              placeholder={form.runner === "shell" ? "cargo test" : "Summarize open PRs"}
              required
            />
          </label>

          <button type="submit" class="btn-primary" disabled={saving || !daemonConnected}>
            {saving
              ? "Saving..."
              : form.editingId !== null
                ? "Save changes"
                : "Create job"}
          </button>
        </form>
      )}

      {error && (
        <div class="tools-banner tools-error" role="alert">
          {error}
        </div>
      )}
      {notice && (
        <div class="tools-banner tools-ok" role="status">
          {notice}
        </div>
      )}

      {jobs.length === 0 ? (
        <div class="empty-card">
          <h2>No cron jobs</h2>
          <p>Schedule recurring shell or agent tasks for any project or globally.</p>
        </div>
      ) : (
        jobs.map((job) => (
          <article key={job.id} class="tools-card">
            <div class="tools-card-head">
              <div class="tools-run-meta">
                <strong>{job.name}</strong>
                <span class="tools-sub">
                  {projectName(job.project)} · {job.schedule} · Next: {formatEpoch(job.next_run)}
                </span>
              </div>
              <span
                class={`badge ${job.enabled ? "tools-status-succeeded" : "badge-stopped"}`}
              >
                {job.enabled ? "active" : "paused"}
              </span>
            </div>
            <pre class="tools-snippet">{summarizeCommand(job.command)}</pre>
            <div class="tools-card-actions tools-actions-wrap">
              <button
                type="button"
                class="btn-primary"
                disabled={!daemonConnected || busyId === job.id}
                onClick={() => void handleRunNow(job)}
              >
                Run
              </button>
              <button
                type="button"
                class="btn-secondary"
                disabled={!daemonConnected || busyId === job.id}
                onClick={() => void handleToggle(job)}
              >
                {job.enabled ? "Pause" : "Resume"}
              </button>
              <button
                type="button"
                class="btn-secondary"
                disabled={!daemonConnected || busyId === job.id}
                onClick={() => startEdit(job)}
              >
                Edit
              </button>
              <button
                type="button"
                class="btn-secondary"
                disabled={!daemonConnected || busyId === job.id}
                onClick={() =>
                  setConfirmDeleteId((cur) => (cur === job.id ? null : job.id))
                }
              >
                Delete
              </button>
            </div>
            {confirmDeleteId === job.id && (
              <div class="tools-confirm">
                <span>Delete &ldquo;{job.name}&rdquo;?</span>
                <div class="tools-card-actions">
                  <button
                    type="button"
                    class="btn-danger"
                    disabled={!daemonConnected || busyId === job.id}
                    onClick={() => void handleDelete(job.id)}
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
            <h3>Recent cron runs</h3>
          </div>
          {runs.map((r) => {
            const jobName =
              jobs.find((j) => j.id === r.job)?.name ?? `job-${r.job}`;
            return (
              <article key={r.id} class="tools-card">
                <div class="tools-card-head">
                  <div class="tools-run-meta">
                    <strong>{jobName}</strong>
                    <span class="tools-sub">
                      {formatEpoch(r.started)}
                      {r.exit_code !== null ? ` · exit ${r.exit_code}` : ""}
                    </span>
                  </div>
                  <span class={`badge tools-status-${r.status}`}>{r.status}</span>
                </div>
                {r.summary && <pre class="tool-detail">{r.summary}</pre>}
              </article>
            );
          })}
        </div>
      )}
    </div>
  );
}
