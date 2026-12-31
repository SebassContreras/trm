import { useEffect, useRef, useState } from "preact/hooks";
import { ApiError, respondApproval } from "../lib/api";
import type { ApprovalOptionDto, PendingApprovalDto } from "../types/generated";

interface Props {
  approval: PendingApprovalDto;
  onResponded: () => void;
}

const MAX_ANSWER_BYTES = 4096;
const utf8Encoder = new TextEncoder();

function optionTone(approval: PendingApprovalDto, opt: ApprovalOptionDto): string {
  if (approval.kind !== "permission") {
    return "approval-opt";
  }
  const low = opt.label.trim().toLowerCase();
  if (low.startsWith("yes")) {
    return "approval-opt approval-opt-allow";
  }
  if (low.startsWith("no")) {
    return "approval-opt approval-opt-deny";
  }
  return "approval-opt";
}

export function ApprovalCard({ approval, onResponded }: Props) {
  const [submittingIdx, setSubmittingIdx] = useState<number | null>(null);
  const [settled, setSettled] = useState(false);
  const [customTexts, setCustomTexts] = useState<Record<number, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [staleNotice, setStaleNotice] = useState<string | null>(null);
  const sendingRef = useRef(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const sendChoice = async (opt: ApprovalOptionDto, text?: string) => {
    if (sendingRef.current || settled) {
      return;
    }
    const trimmed = text?.trim();
    if (opt.accepts_text) {
      if (!trimmed) {
        setError("Enter an answer before submitting.");
        return;
      }
      if (utf8Encoder.encode(trimmed).length > MAX_ANSWER_BYTES) {
        setError("Answer is too long (maximum 4096 UTF-8 bytes).");
        return;
      }
    }
    sendingRef.current = true;
    setSubmittingIdx(opt.index);
    setError(null);
    setStaleNotice(null);
    try {
      await respondApproval(
        approval.session,
        approval.fingerprint,
        opt.index,
        opt.accepts_text ? trimmed : undefined
      );
      if (mountedRef.current) {
        setSettled(true);
        setCustomTexts({});
        onResponded();
      }
    } catch (err) {
      if (!mountedRef.current) {
        return;
      }
      if (err instanceof ApiError && err.code === "approval_stale") {
        setSettled(true);
        setStaleNotice("This request was already answered or changed on the terminal.");
      } else {
        setError(err instanceof Error ? err.message : "Failed to submit response");
      }
    } finally {
      sendingRef.current = false;
      if (mountedRef.current) {
        setSubmittingIdx(null);
      }
    }
  };

  const disabled = submittingIdx !== null || settled;

  return (
    <section
      class="approval-card"
      role="region"
      aria-label={
        approval.kind === "permission" ? "Claude permission request" : "Claude question"
      }
    >
      <div class="approval-head">
        <span class="approval-kicker">
          {approval.kind === "permission" ? "Permission requested" : "Question from Claude"}
        </span>
        <span class="approval-hint">Phone or PC (first wins)</span>
      </div>

      <div class="approval-title">{approval.title}</div>

      {approval.body && <pre class="approval-body">{approval.body}</pre>}

      <div class="approval-options">
        {approval.options.map((opt) => {
          const val = customTexts[opt.index] ?? "";
          return opt.accepts_text ? (
            <form
              key={opt.index}
              class="approval-writein"
              onSubmit={(e) => {
                e.preventDefault();
                void sendChoice(opt, val);
              }}
            >
              <label class="approval-writein-label">
                <span>
                  {opt.index + 1}. {opt.label}
                </span>
                <input
                  type="text"
                  placeholder="Type your answer…"
                  value={val}
                  disabled={disabled}
                  onInput={(e) => {
                    const nextVal = e.currentTarget.value;
                    setCustomTexts((prev) => ({ ...prev, [opt.index]: nextVal }));
                  }}
                />
              </label>
              <button
                type="submit"
                class="btn-primary"
                disabled={disabled || val.trim().length === 0}
              >
                {submittingIdx === opt.index ? "Sending…" : "Send answer"}
              </button>
            </form>
          ) : (
            <button
              key={opt.index}
              type="button"
              class={optionTone(approval, opt)}
              disabled={disabled}
              onClick={() => {
                void sendChoice(opt);
              }}
            >
              <span class="approval-opt-label">
                {opt.index + 1}. {opt.label}
              </span>
              {opt.description && (
                <span class="approval-opt-desc">{opt.description}</span>
              )}
            </button>
          );
        })}
      </div>

      {staleNotice && <div class="notice-banner notice-warn">{staleNotice}</div>}
      {error && <div class="notice-banner notice-danger">{error}</div>}
    </section>
  );
}
