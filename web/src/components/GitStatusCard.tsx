import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import { ApiError, fetchProjectGitStatus } from "../lib/api";
import type { GitChangeKind, GitStatusDto } from "../types/generated";

interface Props {
  projectId: number;
  daemonConnected: boolean;
}

function shortKind(kind: GitChangeKind): string {
  switch (kind) {
    case "modified":
      return "M";
    case "added":
      return "A";
    case "deleted":
      return "D";
    case "renamed":
      return "R";
    case "copied":
      return "C";
    case "type-changed":
      return "T";
    case "untracked":
      return "?";
    case "conflicted":
      return "U";
  }
}

export function GitStatusCard({ projectId, daemonConnected }: Props) {
  const [status, setStatus] = useState<GitStatusDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [notRepo, setNotRepo] = useState(false);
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
    setNotRepo(false);
    try {
      const next = await fetchProjectGitStatus(projectId, undefined, controller.signal);
      if (seq !== seqRef.current || controller.signal.aborted) return;
      setStatus(next);
    } catch (err) {
      if (
        seq !== seqRef.current ||
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        return;
      }
      if (err instanceof ApiError && err.code === "not_a_git_repo") {
        setNotRepo(true);
        setStatus(null);
      } else {
        setError(err instanceof Error ? err.message : "Could not load Git status");
      }
    } finally {
      if (seq === seqRef.current) {
        setLoading(false);
      }
    }
  }, [projectId]);

  useEffect(() => {
    if (daemonConnected) {
      void load();
    } else {
      abortRef.current?.abort();
      setStatus(null);
    }
    return () => {
      abortRef.current?.abort();
    };
  }, [daemonConnected, load]);

  if (notRepo) {
    return (
      <div class="git-card">
        <div class="git-head">
          <span class="tools-sub">Not a Git repository</span>
        </div>
      </div>
    );
  }

  const summary = status?.summary ?? null;
  const branchLabel =
    summary?.branch ??
    status?.branch ??
    (summary?.detached_oid ? `detached @ ${summary.detached_oid}` : "HEAD");

  return (
    <div class="git-card" aria-label="Git status (read-only)">
      <div class="git-head">
        <div class="git-branch-row">
          <span class="git-branch">{branchLabel}</span>
          {summary?.worktree && <span class="badge badge-stopped">{summary.worktree}</span>}
          <span class="tools-sub">Read-only</span>
        </div>
        <button
          type="button"
          class="btn-secondary git-refresh"
          disabled={!daemonConnected || loading}
          onClick={() => void load()}
        >
          {loading ? "..." : "Refresh"}
        </button>
      </div>

      {error && (
        <div class="tools-banner tools-error" role="alert">
          {error}
        </div>
      )}

      {status && (
        <>
          <div class="git-metrics">
            <span class={`git-pill ${(summary?.dirty_count ?? status.changes.length) > 0 ? "git-pill-warn" : ""}`}>
              {summary?.dirty_count ?? status.changes.length} changed
            </span>
            {summary && summary.stash > 0 && (
              <span class="git-pill">{summary.stash} stash</span>
            )}
            {summary && summary.ahead > 0 && (
              <span class="git-pill git-pill-accent">{summary.ahead} to push</span>
            )}
            {summary && summary.behind > 0 && (
              <span class="git-pill">{summary.behind} behind</span>
            )}
            {summary && !summary.has_upstream && (
              <span class="git-pill">no upstream</span>
            )}
          </div>

          {status.changes.length === 0 ? (
            <div class="tools-sub">Working tree clean.</div>
          ) : (
            <ul class="git-changes">
              {status.changes.map((ch) => (
                <li key={`${ch.path}-${ch.old_path ?? ""}`} class="git-change-row">
                  <span class="git-change-codes">
                    {ch.staged ? (
                      <span class="git-code git-code-staged" title={`Staged: ${ch.staged}`}>
                        {shortKind(ch.staged)}
                      </span>
                    ) : (
                      <span class="git-code git-code-empty">·</span>
                    )}
                    {ch.unstaged ? (
                      <span class="git-code git-code-unstaged" title={`Unstaged: ${ch.unstaged}`}>
                        {shortKind(ch.unstaged)}
                      </span>
                    ) : (
                      <span class="git-code git-code-empty">·</span>
                    )}
                  </span>
                  <span class="git-change-path">
                    {ch.old_path ? `${ch.old_path} → ${ch.path}` : ch.path}
                  </span>
                </li>
              ))}
            </ul>
          )}

          {status.truncated && (
            <div class="tools-sub">Showing first changes only (list truncated).</div>
          )}
        </>
      )}
    </div>
  );
}
