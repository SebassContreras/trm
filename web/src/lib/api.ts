import type {
  AgentModelDto,
  ApiErrorBody,
  LaunchAgentRequest,
  LaunchAgentResponse,
  PaneChatDto,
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
  agent: "claude" | "agy",
  signal?: AbortSignal
): Promise<AgentModelDto[]> {
  const res = await fetch(`/api/agents/${agent}/models`, { signal });
  if (!res.ok) {
    throw await parseError(res);
  }
  return (await res.json()) as AgentModelDto[];
}
