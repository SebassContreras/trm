import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { ApiError, fetchPaneChat, sendPanePrompt, stopPaneAgent } from "../lib/api";
import { renderSafeMarkdown } from "../lib/markdown";
import type { ChatEntryDto, PaneChatDto, PaneDto } from "../types/generated";
import { ApprovalCard } from "./ApprovalCard";

interface Props {
  pane: PaneDto;
  daemonConnected: boolean;
  projectName: string;
  tabTitle: string;
  onBack: () => void;
}

type ComposerState = "idle" | "sending" | "queued";

function ChatBubble({ entry }: { entry: ChatEntryDto }) {
  const html = useMemo(
    () => (entry.role === "tool" ? "" : renderSafeMarkdown(entry.text)),
    [entry.role, entry.text]
  );

  if (entry.role === "tool") {
    return (
      <details class={`tool-chip ${entry.is_error ? "tool-error" : ""}`}>
        <summary class="tool-summary">
          <span class="tool-dot" />
          <span class="tool-text">{entry.text}</span>
        </summary>
        {entry.tool_detail && <pre class="tool-detail">{entry.tool_detail}</pre>}
      </details>
    );
  }

  return (
    <article class={`chat-msg chat-${entry.role}`}>
      <div class="chat-role">{entry.role === "user" ? "You" : entry.role}</div>
      {/* Safe: rendered by markdown-it with html: false, strict URL allow-list, and strict CSP */}
      <div class="chat-md" dangerouslySetInnerHTML={{ __html: html }} />
    </article>
  );
}

export function ChatView({
  pane,
  daemonConnected,
  projectName,
  tabTitle,
  onBack,
}: Props) {
  const [chat, setChat] = useState<PaneChatDto | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [composerState, setComposerState] = useState<ComposerState>("idle");
  const [actionError, setActionError] = useState<string | null>(null);
  const [draftWarning, setDraftWarning] = useState<{ text: string; preview: string } | null>(
    null
  );
  const [confirmKill, setConfirmKill] = useState(false);
  const [stopping, setStopping] = useState(false);
  const bottomRef = useRef<HTMLDivElement>(null);
  const prevCountRef = useRef<number>(0);
  const mountedRef = useRef(true);
  const fetchAbortRef = useRef<AbortController | null>(null);
  const fetchSeqRef = useRef(0);
  const queuedTimerRef = useRef<number | null>(null);
  const sendingRef = useRef(false);
  const stoppingRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      fetchAbortRef.current?.abort();
      if (queuedTimerRef.current !== null) {
        window.clearTimeout(queuedTimerRef.current);
        queuedTimerRef.current = null;
      }
    };
  }, []);

  const load = useCallback(async () => {
    fetchAbortRef.current?.abort();
    const controller = new AbortController();
    fetchAbortRef.current = controller;
    const seq = ++fetchSeqRef.current;

    try {
      const next = await fetchPaneChat(pane.id, controller.signal);
      if (!mountedRef.current || seq !== fetchSeqRef.current) {
        return;
      }
      setChat(next);
      setLoadError(null);
    } catch (err) {
      if (
        !mountedRef.current ||
        seq !== fetchSeqRef.current ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      setLoadError(err instanceof Error ? err.message : "Could not load conversation");
    }
  }, [pane.id]);

  // Reload whenever pane ID or live agent status/telemetry changes.
  useEffect(() => {
    void load();
  }, [load, pane.agent_status, pane.running, pane.status_line?.model]);

  // Gently poll without overlapping RPCs while the agent is actively working or viewing a live shell.
  useEffect(() => {
    if (!pane.running) {
      return;
    }
    const active =
      pane.agent === null ||
      pane.agent_status === "working" ||
      pane.agent_status === "waiting-shells" ||
      pane.agent_status === "waiting-subagents";
    if (!active) {
      return;
    }
    let cancelled = false;
    let timer: number | null = null;

    const tick = async () => {
      await load();
      if (!cancelled) {
        timer = window.setTimeout(() => {
          void tick();
        }, 1500);
      }
    };
    timer = window.setTimeout(() => {
      void tick();
    }, 1500);

    return () => {
      cancelled = true;
      if (timer !== null) {
        window.clearTimeout(timer);
      }
    };
  }, [load, pane.running, pane.agent, pane.agent_status]);

  // Auto-scroll when new entries land.
  useEffect(() => {
    const count = chat?.entries.length ?? 0;
    if (count > prevCountRef.current) {
      bottomRef.current?.scrollIntoView({ behavior: "smooth" });
    }
    prevCountRef.current = count;
  }, [chat?.entries.length]);

  const isSupportedAgent =
    pane.running &&
    (pane.agent === "claude" || pane.agent === "agy" || pane.agent === "opencode");
  const dialogBlocksComposer =
    pane.pending_approval !== null || pane.agent_status === "waiting-approval";

  const submitPrompt = async (textToSend: string, force: boolean) => {
    if (sendingRef.current) {
      return;
    }
    const trimmed = textToSend.trim();
    if (!trimmed) {
      return;
    }
    if (queuedTimerRef.current !== null) {
      window.clearTimeout(queuedTimerRef.current);
      queuedTimerRef.current = null;
    }
    sendingRef.current = true;
    setComposerState("sending");
    setActionError(null);
    setDraftWarning(null);
    try {
      await sendPanePrompt(pane.id, textToSend, force);
      if (!mountedRef.current) {
        return;
      }
      setDraft("");
      setComposerState("queued");
      queuedTimerRef.current = window.setTimeout(() => {
        queuedTimerRef.current = null;
        if (!mountedRef.current) {
          return;
        }
        setComposerState("idle");
        void load();
      }, 900);
    } catch (err) {
      if (!mountedRef.current) {
        return;
      }
      setComposerState("idle");
      if (err instanceof ApiError && err.code === "draft_detected") {
        setDraftWarning({
          text: textToSend,
          preview: err.preview || "(unsent text in terminal)",
        });
      } else {
        setActionError(err instanceof Error ? err.message : "Failed to send prompt");
      }
    } finally {
      sendingRef.current = false;
    }
  };

  const handleStop = async (force: boolean) => {
    if (stoppingRef.current) {
      return;
    }
    stoppingRef.current = true;
    setStopping(true);
    setActionError(null);
    try {
      await stopPaneAgent(pane.id, force);
      if (!mountedRef.current) {
        return;
      }
      setConfirmKill(false);
      if (force) {
        onBack();
      } else {
        void load();
      }
    } catch (err) {
      if (!mountedRef.current) {
        return;
      }
      setActionError(err instanceof Error ? err.message : "Stop action failed");
    } finally {
      stoppingRef.current = false;
      if (mountedRef.current) {
        setStopping(false);
      }
    }
  };

  const statusLabel = !pane.running
    ? "stopped"
    : pane.agent_status || "shell";

  return (
    <section class="chat-shell" aria-label={`Conversation for ${pane.name}`}>
      <header class="chat-header">
        <button type="button" class="icon-btn" onClick={onBack} aria-label="Back to agents">
          ←
        </button>
        <div class="chat-header-meta">
          <div class="chat-header-title">
            <span>{pane.name}</span>
            {pane.agent && <span class={`agent-tag ${pane.agent}`}>{pane.agent}</span>}
          </div>
          <div class="pane-sub">
            {projectName} / {tabTitle}
            {pane.status_line?.model ? ` · ${pane.status_line.model}` : ""}
          </div>
        </div>
        <span class={`badge badge-${pane.running && pane.agent_status ? pane.agent_status : "stopped"}`}>
          {statusLabel}
        </span>
      </header>

      {pane.running && (
        <div class="chat-actions">
          <button
            type="button"
            class="chip"
            disabled={stopping}
            onClick={() => {
              void handleStop(false);
            }}
          >
            Interrupt (Ctrl+C)
          </button>
          <button
            type="button"
            class="chip chip-danger"
            disabled={stopping}
            onClick={() => setConfirmKill((prev) => !prev)}
          >
            Kill pane
          </button>
        </div>
      )}

      {confirmKill && (
        <div class="confirm-card" role="alertdialog" aria-label="Confirm kill pane">
          <div class="confirm-title">Kill {pane.name} and all child processes?</div>
          <div class="confirm-sub">
            This force-terminates the pane immediately and removes it from its tab.
          </div>
          <div class="confirm-buttons">
            <button
              type="button"
              class="icon-btn"
              disabled={stopping}
              onClick={() => setConfirmKill(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn-danger"
              disabled={stopping}
              onClick={() => {
                void handleStop(true);
              }}
            >
              {stopping ? "Killing…" : "Confirm kill"}
            </button>
          </div>
        </div>
      )}

      {pane.running && daemonConnected && pane.pending_approval ? (
        <ApprovalCard
          key={pane.pending_approval.fingerprint}
          approval={pane.pending_approval}
          onResponded={() => {
            void load();
          }}
        />
      ) : pane.running && pane.agent_status === "waiting-approval" ? (
        <div class="notice-banner notice-warn">
          {pane.agent === "agy"
            ? "agy is waiting on the desktop terminal. Remote approvals are not supported for agy — respond from your PC."
            : pane.agent === "opencode"
              ? "OpenCode is waiting on the desktop terminal. Remote approvals are only supported for Claude — respond from your PC."
            : "This agent is waiting for an interactive answer on the desktop terminal — open trm on your PC to respond."}
        </div>
      ) : null}

      {pane.agent_status === "rate-limited" && (
        <div class="notice-banner notice-danger">
          This agent hit a quota or rate limit.
        </div>
      )}

      {loadError && <div class="notice-banner notice-danger">{loadError}</div>}

      <div class="chat-stream">
        {chat === null ? (
          <div class="empty-card">
            <p>Loading conversation…</p>
          </div>
        ) : chat.entries.length > 0 ? (
          <>
            {chat.truncated && (
              <div class="chat-truncated">Showing most recent {chat.entries.length} items</div>
            )}
            {chat.entries.map((entry) => (
              <ChatBubble key={entry.index} entry={entry} />
            ))}
          </>
        ) : chat.fallback_screen !== null ? (
          <div class="shell-readonly">
            <div class="shell-readonly-bar">
              <span>
                {pane.agent ? "Waiting for first transcript entry — live screen" : "Read-only shell"}
              </span>
              <button
                type="button"
                class="link-btn"
                onClick={() => {
                  void load();
                }}
              >
                Refresh
              </button>
            </div>
            <pre class="shell-screen">{chat.fallback_screen.join("\n") || "(empty screen)"}</pre>
          </div>
        ) : (
          <div class="empty-card">
            <h2>No transcript available</h2>
            <p>
              {pane.running
                ? "Send a prompt below to start the conversation."
                : "This pane is stopped. Open it on your desktop trm window to resume it."}
            </p>
          </div>
        )}

        {(pane.agent_status === "working" ||
          pane.agent_status === "waiting-shells" ||
          pane.agent_status === "waiting-subagents") && (
          <div class="working-indicator">
            <span class="pulse-dot" />
            <span>
              {pane.agent_status === "waiting-shells"
                ? "Waiting for background shell commands…"
                : pane.agent_status === "waiting-subagents"
                  ? "Waiting for background subagents…"
                  : `${pane.agent || "Agent"} is working…`}
            </span>
          </div>
        )}
        <div ref={bottomRef} />
      </div>

      {isSupportedAgent && !dialogBlocksComposer && (
        <div class="composer-wrap">
          {draftWarning && (
            <div class="confirm-card" role="alert">
              <div class="confirm-title">Unsent draft detected on desktop terminal</div>
              <pre class="draft-preview">{draftWarning.preview}</pre>
              <div class="confirm-buttons">
                <button
                  type="button"
                  class="icon-btn"
                  disabled={composerState === "sending"}
                  onClick={() => setDraftWarning(null)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="btn-primary"
                  disabled={composerState === "sending"}
                  onClick={() => {
                    void submitPrompt(draftWarning.text, true);
                  }}
                >
                  Send anyway
                </button>
              </div>
            </div>
          )}

          {actionError && <div class="notice-banner notice-danger">{actionError}</div>}

          <form
            class="composer"
            onSubmit={(e) => {
              e.preventDefault();
              void submitPrompt(draft, false);
            }}
          >
            <textarea
              class="composer-input"
              rows={2}
              placeholder={`Message ${pane.agent}…`}
              value={draft}
              disabled={composerState === "sending"}
              onInput={(e) => setDraft(e.currentTarget.value)}
            />
            <button
              type="submit"
              class="btn-primary composer-send"
              disabled={composerState === "sending" || draft.trim().length === 0}
            >
              {composerState === "sending"
                ? "Sending…"
                : composerState === "queued"
                  ? "Queued ✓"
                  : "Send"}
            </button>
          </form>
        </div>
      )}
    </section>
  );
}
