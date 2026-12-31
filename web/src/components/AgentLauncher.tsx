import { useEffect, useRef, useState } from "preact/hooks";
import { fetchAgentModels, launchAgent } from "../lib/api";
import type {
  AgentKind,
  AgentModelDto,
  LaunchAgentResponse,
  PermissionMode,
  ProjectDto,
} from "../types/generated";

interface Props {
  projects: ProjectDto[];
  initialProjectId: number | null;
  onClose: () => void;
  onLaunched: (res: LaunchAgentResponse) => void;
}

const PERMISSIONS: { value: PermissionMode; label: string }[] = [
  { value: "standard", label: "Standard (ask)" },
  { value: "accept-edits", label: "Accept edits" },
  { value: "auto", label: "Auto" },
  { value: "plan", label: "Plan" },
];

const OPENCODE_PERMISSIONS: { value: PermissionMode; label: string }[] = [
  { value: "standard", label: "Standard (ask)" },
  { value: "auto", label: "Auto" },
];

const EFFORTS = ["", "low", "medium", "high", "max"];

export function AgentLauncher({
  projects,
  initialProjectId,
  onClose,
  onLaunched,
}: Props) {
  const [agent, setAgent] = useState<AgentKind>("claude");
  const [projectId, setProjectId] = useState<number>(
    initialProjectId ?? projects[0]?.id ?? 0
  );
  const [name, setName] = useState("");
  const [model, setModel] = useState("");
  const [effort, setEffort] = useState("");
  const [permission, setPermission] = useState<PermissionMode>("standard");
  const [prompt, setPrompt] = useState("");
  const [models, setModels] = useState<AgentModelDto[]>([]);
  const [modelsWarning, setModelsWarning] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mountedRef = useRef(true);
  const submittingRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    setModels([]);
    setModel("");
    setModelsWarning(null);
    if (agent === "opencode") {
      if (permission !== "standard" && permission !== "auto") {
        setPermission("standard");
      }
      return () => {
        controller.abort();
      };
    }
    void fetchAgentModels(agent, controller.signal)
      .then((list) => {
        if (!controller.signal.aborted && mountedRef.current) {
          setModels(list);
        }
      })
      .catch((err) => {
        if (
          controller.signal.aborted ||
          !mountedRef.current ||
          (err instanceof DOMException && err.name === "AbortError")
        ) {
          return;
        }
        setModelsWarning("Could not load model list; using agent default.");
      });
    return () => {
      controller.abort();
    };
  }, [agent]);

  const handleSubmit = async (e: Event) => {
    e.preventDefault();
    if (submittingRef.current) {
      return;
    }
    if (!projectId) {
      setError("Select an existing project first.");
      return;
    }
    submittingRef.current = true;
    setSubmitting(true);
    setError(null);
    try {
      const effectivePermission: PermissionMode =
        agent === "opencode" && permission !== "auto" ? "standard" : permission;
      const res = await launchAgent({
        project: projectId,
        agent,
        name: name.trim() || null,
        model: agent === "opencode" ? null : model || null,
        effort: agent === "claude" && effort ? effort : null,
        permission: effectivePermission,
        prompt: prompt.trim() || null,
      });
      if (mountedRef.current) {
        onLaunched(res);
      }
    } catch (err) {
      if (mountedRef.current) {
        setError(err instanceof Error ? err.message : "Could not launch agent");
      }
    } finally {
      submittingRef.current = false;
      if (mountedRef.current) {
        setSubmitting(false);
      }
    }
  };

  return (
    <section class="launcher-card" aria-label="Launch new agent">
      <header class="launcher-head">
        <h2>New agent</h2>
        <button
          type="button"
          class="icon-btn"
          disabled={submitting}
          onClick={onClose}
          aria-label="Close launcher"
        >
          ✕
        </button>
      </header>

      <form class="launcher-form" onSubmit={(e) => void handleSubmit(e)}>
        <div class="segmented segmented-3" role="group" aria-label="Agent type">
          <button
            type="button"
            class={`seg-btn ${agent === "claude" ? "active" : ""}`}
            onClick={() => setAgent("claude")}
          >
            Claude
          </button>
          <button
            type="button"
            class={`seg-btn ${agent === "agy" ? "active" : ""}`}
            onClick={() => setAgent("agy")}
          >
            agy
          </button>
          <button
            type="button"
            class={`seg-btn ${agent === "opencode" ? "active" : ""}`}
            onClick={() => setAgent("opencode")}
          >
            OpenCode
          </button>
        </div>

        <label class="field">
          <span>Project</span>
          <select
            value={projectId}
            onChange={(e) => setProjectId(Number(e.currentTarget.value))}
          >
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>

        <label class="field">
          <span>Task name (optional)</span>
          <input
            type="text"
            maxLength={64}
            placeholder={agent}
            value={name}
            onInput={(e) => setName(e.currentTarget.value)}
          />
        </label>

        <div class="field-row">
          <label class="field">
            <span>Permission mode</span>
            <select
              value={permission}
              onChange={(e) => setPermission(e.currentTarget.value as PermissionMode)}
            >
              {(agent === "opencode" ? OPENCODE_PERMISSIONS : PERMISSIONS).map((p) => (
                <option key={p.value} value={p.value}>
                  {p.label}
                </option>
              ))}
            </select>
          </label>

          {agent === "claude" && (
            <label class="field">
              <span>Effort</span>
              <select
                value={effort}
                onChange={(e) => setEffort(e.currentTarget.value)}
              >
                {EFFORTS.map((ev) => (
                  <option key={ev || "default"} value={ev}>
                    {ev || "Default"}
                  </option>
                ))}
              </select>
            </label>
          )}
        </div>

        {agent === "opencode" && (
          <div class="pane-sub">OpenCode selects its model inside the TUI.</div>
        )}

        {modelsWarning && <div class="pane-sub">{modelsWarning}</div>}

        {models.length > 0 && (
          <label class="field">
            <span>Model</span>
            <select
              value={model}
              onChange={(e) => setModel(e.currentTarget.value)}
            >
              <option value="">Default</option>
              {models.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.label}
                </option>
              ))}
            </select>
          </label>
        )}

        <label class="field">
          <span>Initial prompt (optional)</span>
          <textarea
            rows={3}
            placeholder="Leave empty to open at the prompt…"
            value={prompt}
            onInput={(e) => setPrompt(e.currentTarget.value)}
          />
        </label>

        {error && <div class="notice-banner notice-danger">{error}</div>}

        <div class="confirm-buttons">
          <button type="button" class="icon-btn" onClick={onClose} disabled={submitting}>
            Cancel
          </button>
          <button type="submit" class="btn-primary" disabled={submitting}>
            {submitting ? "Launching…" : `Launch ${agent}`}
          </button>
        </div>
      </form>
    </section>
  );
}
