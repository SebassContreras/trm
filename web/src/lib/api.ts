import type {
  AgentKind,
  AgentModelDto,
  AgentUsageDto,
  ApiErrorBody,
  CommandRunDto,
  CreateCronJobRequest,
  CronJobDto,
  CronOverviewDto,
  CronRunDto,
  DaemonListDto,
  GitStatusDto,
  LaunchAgentRequest,
  LaunchAgentResponse,
  PaneChatDto,
  ProcessDto,
  ProcessKillTarget,
  PushConfigDto,
  PushSubscribeRequest,
  RunCronResponse,
  SnippetDto,
  UpdateCronJobRequest,
} from "../types/generated";

export class ApiError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly preview?: string;

  constructor(status: number, body: ApiErrorBody) {
    super(body.error);
    this.status = status;
    this.code = body.code;
    this.preview = body.preview;
  }
}

async function parseError(res: Response): Promise<ApiError> {
  try {
    const body = (await res.json()) as ApiErrorBody;
    if (body && typeof body.error === "string") {
      return new ApiError(res.status, body);
    }
  } catch {
    // Fall through to status text.
  }
  return new ApiError(res.status, { error: `Request failed (${res.status})` });
}

export async function fetchPaneChat(
  session: number,
  signal?: AbortSignal
): Promise<PaneChatDto> {
  const res = await fetch(`/api/panes/${session}/chat`, { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as PaneChatDto;
}

export async function sendPanePrompt(
  session: number,
  text: string,
  force: boolean
): Promise<void> {
  const res = await fetch(`/api/panes/${session}/prompt`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ text, force }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function respondApproval(
  session: number,
  fingerprint: string,
  optionIndex: number,
  text?: string
): Promise<void> {
  const res = await fetch(`/api/panes/${session}/approval`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      fingerprint,
      option_index: optionIndex,
      text: text ?? null,
    }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function stopPaneAgent(session: number, force: boolean): Promise<void> {
  const res = await fetch(`/api/panes/${session}/stop`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ force }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function launchAgent(
  req: LaunchAgentRequest
): Promise<LaunchAgentResponse> {
  const res = await fetch("/api/agents/launch", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(req),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as LaunchAgentResponse;
}

export async function fetchAgentModels(
  agent: AgentKind,
  signal?: AbortSignal
): Promise<AgentModelDto[]> {
  const res = await fetch(`/api/agents/${agent}/models`, { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as AgentModelDto[];
}

export async function fetchPrompts(signal?: AbortSignal): Promise<SnippetDto[]> {
  const res = await fetch("/api/prompts", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as SnippetDto[];
}

export async function createPrompt(title: string, text: string): Promise<SnippetDto> {
  const res = await fetch("/api/prompts", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ title, text }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as SnippetDto;
}

export async function deletePrompt(id: number): Promise<void> {
  const res = await fetch(`/api/prompts/${id}`, { method: "DELETE" });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function sendSavedPrompt(
  id: number,
  session: number,
  force: boolean
): Promise<void> {
  const res = await fetch(`/api/prompts/${id}/send`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session, force }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function fetchCommands(signal?: AbortSignal): Promise<SnippetDto[]> {
  const res = await fetch("/api/commands", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as SnippetDto[];
}

export async function createCommand(title: string, text: string): Promise<SnippetDto> {
  const res = await fetch("/api/commands", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ title, text }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as SnippetDto;
}

export async function deleteCommand(id: number): Promise<void> {
  const res = await fetch(`/api/commands/${id}`, { method: "DELETE" });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function runSavedCommand(
  id: number,
  project: number,
  cwd?: string
): Promise<CommandRunDto> {
  const res = await fetch(`/api/commands/${id}/run`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ project, cwd: cwd ?? null }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CommandRunDto;
}

export async function fetchCommandRuns(signal?: AbortSignal): Promise<CommandRunDto[]> {
  const res = await fetch("/api/command-runs", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CommandRunDto[];
}

export async function killCommandRun(id: number): Promise<void> {
  const res = await fetch(`/api/command-runs/${id}/kill`, { method: "POST" });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function fetchProcesses(signal?: AbortSignal): Promise<ProcessDto[]> {
  const res = await fetch("/api/processes", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as ProcessDto[];
}

export async function killProcess(
  target: ProcessKillTarget,
  id: number
): Promise<void> {
  const res = await fetch("/api/processes/kill", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ target, id }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function fetchProjectGitStatus(
  projectId: number,
  session?: number,
  signal?: AbortSignal
): Promise<GitStatusDto> {
  const qs = session !== undefined ? `?session=${session}` : "";
  const res = await fetch(`/api/projects/${projectId}/git${qs}`, { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as GitStatusDto;
}

export async function fetchCrons(signal?: AbortSignal): Promise<CronOverviewDto> {
  const res = await fetch("/api/crons", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CronOverviewDto;
}

export async function createCron(req: CreateCronJobRequest): Promise<CronJobDto> {
  const res = await fetch("/api/crons", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(req),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CronJobDto;
}

export async function updateCron(
  id: number,
  req: UpdateCronJobRequest
): Promise<CronJobDto> {
  const res = await fetch(`/api/crons/${id}`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(req),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CronJobDto;
}

export async function toggleCron(id: number, enabled: boolean): Promise<CronJobDto> {
  const res = await fetch(`/api/crons/${id}/toggle`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ enabled }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CronJobDto;
}

export async function runCron(id: number): Promise<RunCronResponse> {
  const res = await fetch(`/api/crons/${id}/run`, { method: "POST" });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as RunCronResponse;
}

export async function deleteCron(id: number): Promise<void> {
  const res = await fetch(`/api/crons/${id}`, { method: "DELETE" });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function fetchCronRuns(
  job?: number,
  limit = 15,
  signal?: AbortSignal
): Promise<CronRunDto[]> {
  const params = new URLSearchParams();
  if (job !== undefined) params.set("job", String(job));
  params.set("limit", String(limit));
  const res = await fetch(`/api/crons/runs?${params.toString()}`, { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as CronRunDto[];
}

export async function fetchUsage(signal?: AbortSignal): Promise<AgentUsageDto[]> {
  const res = await fetch("/api/usage", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as AgentUsageDto[];
}

export async function fetchDaemons(signal?: AbortSignal): Promise<DaemonListDto> {
  const res = await fetch("/api/daemons", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as DaemonListDto;
}

export async function selectDaemon(id: string): Promise<DaemonListDto> {
  const res = await fetch("/api/daemons/select", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as DaemonListDto;
}

export async function fetchPushConfig(signal?: AbortSignal): Promise<PushConfigDto> {
  const res = await fetch("/api/push/config", { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as PushConfigDto;
}

export async function subscribePush(req: PushSubscribeRequest): Promise<void> {
  const res = await fetch("/api/push/subscribe", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(req),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}

export async function unsubscribePush(endpoint: string): Promise<void> {
  const res = await fetch("/api/push/unsubscribe", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ endpoint }),
  });
  if (!res.ok) {
    throw await parseError(res);
  }
}
