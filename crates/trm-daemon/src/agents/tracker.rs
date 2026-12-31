//! Lifecycle state machine reconciling structured agent hooks with passive screen polling.

use std::time::{Duration, Instant};

use trm_proto::{AgentKind, AgentStatus};

use super::screen::is_rate_limit_error;

/// How long the screen heuristic must contradict a hook state before correcting it.
const HOOK_STALE_CORRECTION: Duration = Duration::from_secs(5);

/// Parses the number of background tasks reported by an `agy:waiting_shells[:N]` hook event.
pub fn agy_waiting_shells_count(event: &str) -> Option<usize> {
    if event == "agy:waiting_shells" {
        Some(1)
    } else {
        event
            .strip_prefix("agy:waiting_shells:")?
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
    }
}

/// Maps an agent lifecycle hook event name (and optional error payload) to its agent kind and
/// status.
pub fn hook_status(event: &str, error: Option<&str>) -> Option<(AgentKind, AgentStatus)> {
    if agy_waiting_shells_count(event).is_some() {
        return Some((AgentKind::Agy, AgentStatus::WaitingShells));
    }
    match event {
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
            Some((AgentKind::Claude, AgentStatus::Working))
        }
        "PermissionRequest" | "AskUserQuestion" => {
            Some((AgentKind::Claude, AgentStatus::WaitingApproval))
        }
        "Stop" => Some((AgentKind::Claude, AgentStatus::Idle)),
        "StopFailure" => {
            let status = if error.is_some_and(is_rate_limit_error) {
                AgentStatus::RateLimited
            } else {
                AgentStatus::Idle
            };
            Some((AgentKind::Claude, status))
        }
        "agy:working" | "agy:tool_use" => Some((AgentKind::Agy, AgentStatus::Working)),
        "agy:waiting_subagents" => Some((AgentKind::Agy, AgentStatus::WaitingSubagents)),
        "agy:waiting_approval" => Some((AgentKind::Agy, AgentStatus::WaitingApproval)),
        "agy:rate_limited" => Some((AgentKind::Agy, AgentStatus::RateLimited)),
        "agy:error" => {
            let status = if error.is_some_and(is_rate_limit_error) {
                AgentStatus::RateLimited
            } else {
                AgentStatus::Idle
            };
            Some((AgentKind::Agy, status))
        }
        "agy:idle" => Some((AgentKind::Agy, AgentStatus::Idle)),
        "opencode:working" => Some((AgentKind::Opencode, AgentStatus::Working)),
        "opencode:waiting_subagents" => Some((AgentKind::Opencode, AgentStatus::WaitingSubagents)),
        "opencode:waiting_approval" => Some((AgentKind::Opencode, AgentStatus::WaitingApproval)),
        "opencode:rate_limited" => Some((AgentKind::Opencode, AgentStatus::RateLimited)),
        "opencode:idle" => Some((AgentKind::Opencode, AgentStatus::Idle)),
        _ => None,
    }
}

/// Authoritative lifecycle state last reported by an agent hook or status-line callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HookState {
    kind: AgentKind,
    status: AgentStatus,
    /// True right after Claude's `StopFailure` without a machine-readable rate-limit error,
    /// allowing a strict CLI error banner on screen to promote to `RateLimited` without risking
    /// false positives on normal `Stop` turns.
    after_stop_failure: bool,
    /// Background task count reported by `agy:waiting_shells[:N]` so subsequent polls can clear
    /// `WaitingShells` if those tasks turn out to be servers after binding their ports.
    waiting_shells: usize,
}

/// Turns what is observed on each poll or hook event into the state transitions to announce.
#[derive(Debug, Default)]
pub struct Tracker {
    current: Option<(AgentKind, AgentStatus)>,
    hook: Option<HookState>,
    contradicted_since: Option<Instant>,
}

impl Tracker {
    pub fn current(&self) -> Option<(AgentKind, AgentStatus)> {
        self.current
    }

    /// Applies an authoritative lifecycle hook event.
    pub fn apply_hook(
        &mut self,
        event: &str,
        error: Option<&str>,
    ) -> Option<(AgentKind, AgentStatus)> {
        let (kind, status) = hook_status(event, error)?;
        // Claude's own turn resumes with `UserPromptSubmit`, so until then a finished tool is one
        // of a subagent.
        if self.current == Some((AgentKind::Claude, AgentStatus::WaitingSubagents))
            && matches!(
                event,
                "PostToolUse" | "PostToolUseFailure" | "PermissionDenied"
            )
        {
            return None;
        }
        let prev_hook = self.hook;
        let next_hook = HookState {
            kind,
            status,
            after_stop_failure: event == "StopFailure" && status == AgentStatus::Idle,
            waiting_shells: agy_waiting_shells_count(event).unwrap_or(0),
        };
        self.hook = Some(next_hook);
        self.contradicted_since = None;

        // `agy` reports `tool_use` without `tool_confirmation_pending` while `ask_question`
        // is open on screen. When repeated `agy:tool_use`/`agy:working` updates arrive while
        // the screen has promoted the pane to `WaitingApproval`, keep `WaitingApproval` until
        // the hook itself transitions or the screen clears the prompt.
        if kind == AgentKind::Agy
            && prev_hook.is_some_and(|p| p.kind == kind && p.status == status)
            && self.current == Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        {
            return None;
        }

        self.transition((kind, status))
    }

    /// Applies Claude's `Stop` hook when commands it waits for still run in the background, so that
    /// its turn is not announced as finished until the next look at the screen.
    pub fn apply_stop_with_shells(&mut self) -> Option<(AgentKind, AgentStatus)> {
        self.hook = Some(HookState {
            kind: AgentKind::Claude,
            status: AgentStatus::Idle,
            after_stop_failure: false,
            waiting_shells: 0,
        });
        self.contradicted_since = None;
        self.transition((AgentKind::Claude, AgentStatus::WaitingShells))
    }

    /// Background task count currently held by an authoritative `agy:waiting_shells` hook.
    pub fn agy_waiting_shells(&self) -> Option<usize> {
        let hook = self.hook?;
        (hook.kind == AgentKind::Agy
            && hook.status == AgentStatus::WaitingShells
            && hook.waiting_shells > 0)
            .then_some(hook.waiting_shells)
    }

    /// Downgrades an `agy:waiting_shells` hook to `Idle` once every reported task is a server.
    pub fn clear_agy_waiting_shells(&mut self) {
        if let Some(hook) = self.hook.as_mut()
            && hook.kind == AgentKind::Agy
            && hook.status == AgentStatus::WaitingShells
        {
            hook.status = AgentStatus::Idle;
            hook.waiting_shells = 0;
            self.contradicted_since = None;
        }
    }

    /// `None` means no agent is running in the pane. Returns the event to announce, if the
    /// state changed.
    pub fn observe(
        &mut self,
        seen: Option<(AgentKind, AgentStatus)>,
    ) -> Option<(AgentKind, AgentStatus)> {
        let Some(next) = seen else {
            self.hook = None;
            self.contradicted_since = None;
            if let Some((kind, _)) = self.current.take() {
                return Some((kind, AgentStatus::Done));
            }
            return None;
        };

        if let Some(hook) = self.hook
            && hook.kind == next.0
        {
            return match hook.kind {
                AgentKind::Claude => self.observe_claude_with_hook(hook, next.1),
                AgentKind::Agy => self.observe_agy_with_hook(hook.status, next.1),
                // The plugin reads OpenCode's own state, so the screen never overrules it.
                AgentKind::Opencode => self.transition((AgentKind::Opencode, hook.status)),
            };
        }

        self.transition(next)
    }

    fn observe_claude_with_hook(
        &mut self,
        hook: HookState,
        screen_status: AgentStatus,
    ) -> Option<(AgentKind, AgentStatus)> {
        if hook.status == AgentStatus::RateLimited {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::RateLimited));
        }

        // Interactive prompts on screen (e.g. `AskUserQuestion`, trust dialog, or MCP
        // elicitation when no hook fired) promote immediately instead of waiting 5 seconds.
        if screen_status == AgentStatus::WaitingApproval
            && hook.status != AgentStatus::WaitingApproval
        {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::WaitingApproval));
        }

        // `Stop` also fires when the turn ends with subagents still running; only the screen says so.
        if screen_status == AgentStatus::WaitingSubagents
            && hook.status != AgentStatus::WaitingApproval
        {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::WaitingSubagents));
        }

        // The same goes for commands in the background, but those are also there while it works.
        if screen_status == AgentStatus::WaitingShells && hook.status == AgentStatus::Idle {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::WaitingShells));
        }

        // After `StopFailure` without a structured error payload, a strict rate-limit banner
        // on screen may still promote immediately. Normal `Stop` turns never promote from text.
        if hook.after_stop_failure && screen_status == AgentStatus::RateLimited {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::RateLimited));
        }

        // Ignore screen-guessed `RateLimited` while a normal `Stop` hook says `Idle`, so chat
        // prose discussing limits never overrides a finished turn. A stale `Working` hook that
        // missed `StopFailure` still transitions straight to `RateLimited` after the grace window.
        let effective_screen =
            if screen_status == AgentStatus::RateLimited && hook.status == AgentStatus::Idle {
                AgentStatus::Idle
            } else {
                screen_status
            };

        // If the screen had promoted to `WaitingApproval` and the prompt just closed while
        // the hook state is still `Working`/`Idle`, reconcile back immediately.
        if effective_screen == hook.status {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, hook.status));
        }

        let next = (AgentKind::Claude, effective_screen);
        if self.current == Some(next) {
            self.contradicted_since = None;
            return None;
        }
        let since = *self.contradicted_since.get_or_insert_with(Instant::now);
        if since.elapsed() < HOOK_STALE_CORRECTION {
            return None;
        }
        self.hook = None;
        self.contradicted_since = None;
        self.current = Some(next);
        Some(next)
    }

    fn observe_agy_with_hook(
        &mut self,
        hook_status: AgentStatus,
        screen_status: AgentStatus,
    ) -> Option<(AgentKind, AgentStatus)> {
        // Explicit `tool_confirmation_pending` / `reviewing` is authoritative.
        if hook_status == AgentStatus::WaitingApproval {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::WaitingApproval));
        }

        // Interactive screen prompts (e.g. `ask_question`, where `agy` emits `tool_use`
        // without `tool_confirmation_pending`) promote immediately to `WaitingApproval`.
        if screen_status == AgentStatus::WaitingApproval {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::WaitingApproval));
        }

        // Structured quota / error rate-limit from `trm statusline` is authoritative.
        if hook_status == AgentStatus::RateLimited {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::RateLimited));
        }

        // Authoritative `Working`, `WaitingSubagents` and `WaitingShells` may show no spinner on
        // screen, so screen polling must never downgrade them to `Idle`.
        if matches!(
            hook_status,
            AgentStatus::Working | AgentStatus::WaitingSubagents | AgentStatus::WaitingShells
        ) {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, hook_status));
        }

        // Hook says `Idle`. If screen shows `Working` continuously for `HOOK_STALE_CORRECTION`
        // (e.g. user ran `/statusline off`), drop the stale hook and fall back to screen.
        // Screen-guessed `RateLimited` never overrides structured `agy:idle`.
        if screen_status == AgentStatus::Working {
            let since = *self.contradicted_since.get_or_insert_with(Instant::now);
            if since.elapsed() < HOOK_STALE_CORRECTION {
                return self.transition((AgentKind::Agy, AgentStatus::Idle));
            }
            self.hook = None;
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::Working));
        }

        self.contradicted_since = None;
        self.transition((AgentKind::Agy, AgentStatus::Idle))
    }

    fn transition(&mut self, next: (AgentKind, AgentStatus)) -> Option<(AgentKind, AgentStatus)> {
        if self.current == Some(next) {
            None
        } else {
            self.current = Some(next);
            Some(next)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_agy_hooks_preserve_working_across_idle_screen_and_promote_ask_question() {
        let mut tracker = Tracker::default();

        assert_eq!(
            tracker.apply_hook("agy:idle", None),
            Some((AgentKind::Agy, AgentStatus::Idle))
        );
        assert_eq!(
            tracker.apply_hook("agy:working", None),
            Some((AgentKind::Agy, AgentStatus::Working))
        );
        assert_eq!(
            tracker.observe(Some((AgentKind::Agy, AgentStatus::Idle))),
            None
        );
        assert_eq!(
            tracker.current(),
            Some((AgentKind::Agy, AgentStatus::Working))
        );

        assert_eq!(tracker.apply_hook("agy:tool_use", None), None);
        assert_eq!(
            tracker.observe(Some((AgentKind::Agy, AgentStatus::WaitingApproval))),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        assert_eq!(tracker.apply_hook("agy:tool_use", None), None);
        assert_eq!(
            tracker.current(),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        assert_eq!(
            tracker.observe(Some((AgentKind::Agy, AgentStatus::Working))),
            Some((AgentKind::Agy, AgentStatus::Working))
        );

        assert_eq!(
            tracker.apply_hook("agy:waiting_approval", None),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        assert_eq!(
            tracker.observe(Some((AgentKind::Agy, AgentStatus::Idle))),
            None
        );

        assert_eq!(
            tracker.apply_hook("agy:idle", None),
            Some((AgentKind::Agy, AgentStatus::Idle))
        );
        assert_eq!(
            tracker.observe(None),
            Some((AgentKind::Agy, AgentStatus::Done))
        );
    }

    #[test]
    fn tracker_claude_hooks_cover_failures_and_promote_ask_question_immediately() {
        let mut tracker = Tracker::default();
        assert_eq!(
            tracker.apply_hook("UserPromptSubmit", None),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        assert_eq!(
            tracker.apply_hook("PermissionRequest", None),
            Some((AgentKind::Claude, AgentStatus::WaitingApproval))
        );
        assert_eq!(
            tracker.apply_hook("PostToolUseFailure", None),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        assert_eq!(
            tracker.observe(Some((AgentKind::Claude, AgentStatus::WaitingApproval))),
            Some((AgentKind::Claude, AgentStatus::WaitingApproval))
        );
        assert_eq!(
            tracker.observe(Some((AgentKind::Claude, AgentStatus::Working))),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        assert_eq!(
            tracker.apply_hook("StopFailure", None),
            Some((AgentKind::Claude, AgentStatus::Idle))
        );
    }

    #[test]
    fn waiting_for_subagents_lasts_until_the_agent_goes_on() {
        let claude = |status| Some((AgentKind::Claude, status));
        let mut tracker = Tracker::default();
        tracker.apply_hook("UserPromptSubmit", None);
        assert_eq!(tracker.apply_hook("Stop", None), claude(AgentStatus::Idle));
        assert_eq!(
            tracker.observe(claude(AgentStatus::WaitingSubagents)),
            claude(AgentStatus::WaitingSubagents)
        );
        // The tools of the subagent do not make its parent look busy.
        assert_eq!(tracker.apply_hook("PostToolUse", None), None);
        assert_eq!(tracker.observe(claude(AgentStatus::WaitingSubagents)), None);
        // Its permission prompts do need the user.
        assert_eq!(
            tracker.apply_hook("PermissionRequest", None),
            claude(AgentStatus::WaitingApproval)
        );
        assert_eq!(
            tracker.apply_hook("PostToolUse", None),
            claude(AgentStatus::Working)
        );
        assert_eq!(
            tracker.observe(claude(AgentStatus::WaitingSubagents)),
            claude(AgentStatus::WaitingSubagents)
        );
        assert_eq!(
            tracker.apply_hook("UserPromptSubmit", None),
            claude(AgentStatus::Working)
        );
        assert_eq!(tracker.apply_hook("Stop", None), claude(AgentStatus::Idle));

        // The others report it themselves, and their idle screen does not overrule it.
        for (kind, event) in [
            (AgentKind::Agy, "agy:waiting_subagents"),
            (AgentKind::Opencode, "opencode:waiting_subagents"),
            (AgentKind::Agy, "agy:waiting_shells"),
            (AgentKind::Agy, "agy:waiting_shells:2"),
        ] {
            let mut tracker = Tracker::default();
            let waiting = hook_status(event, None);
            assert_eq!(waiting.map(|(kind, _)| kind), Some(kind));
            assert_eq!(tracker.apply_hook(event, None), waiting);
            assert_eq!(tracker.observe(Some((kind, AgentStatus::Idle))), None);
            assert_eq!(tracker.current(), waiting);
        }

        // Clearing agy:waiting_shells once all tasks are servers lets observe() emit Idle.
        let mut agy = Tracker::default();
        assert_eq!(
            agy.apply_hook("agy:waiting_shells:2", None),
            Some((AgentKind::Agy, AgentStatus::WaitingShells))
        );
        assert_eq!(agy.agy_waiting_shells(), Some(2));
        agy.clear_agy_waiting_shells();
        assert_eq!(agy.agy_waiting_shells(), None);
        assert_eq!(
            agy.observe(Some((AgentKind::Agy, AgentStatus::Idle))),
            Some((AgentKind::Agy, AgentStatus::Idle))
        );
    }

    #[test]
    fn waiting_for_shells_starts_with_the_stop_and_never_while_working() {
        let claude = |status| Some((AgentKind::Claude, status));
        let mut tracker = Tracker::default();
        tracker.apply_hook("UserPromptSubmit", None);
        // Between two tools the footer already counts the shells.
        assert_eq!(tracker.observe(claude(AgentStatus::WaitingShells)), None);
        // No `Idle` in between, which would look like a finished turn.
        assert_eq!(
            tracker.apply_stop_with_shells(),
            claude(AgentStatus::WaitingShells)
        );
        // The last frame of the spinner is still on the screen.
        assert_eq!(tracker.observe(claude(AgentStatus::Working)), None);
        assert_eq!(tracker.observe(claude(AgentStatus::WaitingShells)), None);
        assert_eq!(
            tracker.apply_hook("UserPromptSubmit", None),
            claude(AgentStatus::Working)
        );
        // A `Stop` that came before the footer showed them is corrected at once, and so is the
        // wait when the user ends them.
        tracker.apply_hook("Stop", None);
        assert_eq!(
            tracker.observe(claude(AgentStatus::WaitingShells)),
            claude(AgentStatus::WaitingShells)
        );
        assert_eq!(
            tracker.observe(claude(AgentStatus::Idle)),
            claude(AgentStatus::Idle)
        );
    }

    #[test]
    fn tracker_reports_only_changes_and_ends_with_done() {
        let mut tracker = Tracker::default();
        let working = Some((AgentKind::Claude, AgentStatus::Working));
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.observe(working), working);
        assert_eq!(tracker.observe(working), None);
        let waiting = Some((AgentKind::Claude, AgentStatus::WaitingApproval));
        assert_eq!(tracker.observe(waiting), waiting);
        assert_eq!(
            tracker.observe(None),
            Some((AgentKind::Claude, AgentStatus::Done))
        );
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.current(), None);
    }

    #[test]
    fn structured_rate_limits_win_and_screen_text_does_not_override_healthy_hooks() {
        // Claude StopFailure with rate_limit error transitions immediately via hook.
        let mut claude = Tracker::default();
        assert_eq!(
            claude.apply_hook("StopFailure", Some("rate_limit_error")),
            Some((AgentKind::Claude, AgentStatus::RateLimited))
        );
        // Idle screen does not clear structured RateLimited until a new hook arrives.
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::Idle))),
            None
        );
        assert_eq!(
            claude.apply_hook("UserPromptSubmit", None),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        // Normal Stop must NOT be overridden by RateLimited screen text.
        assert_eq!(
            claude.apply_hook("Stop", None),
            Some((AgentKind::Claude, AgentStatus::Idle))
        );
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::RateLimited))),
            None
        );
        // StopFailure without error detail still allows a strict screen banner to promote.
        assert_eq!(claude.apply_hook("StopFailure", None), None);
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::RateLimited))),
            Some((AgentKind::Claude, AgentStatus::RateLimited))
        );

        // A stale Working hook whose StopFailure never arrived corrects straight to RateLimited
        // after HOOK_STALE_CORRECTION instead of flashing Idle.
        assert_eq!(
            claude.apply_hook("UserPromptSubmit", None),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::RateLimited))),
            None
        );
        claude.contradicted_since = Some(Instant::now() - HOOK_STALE_CORRECTION);
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::RateLimited))),
            Some((AgentKind::Claude, AgentStatus::RateLimited))
        );

        // Agy uses structured statusline events; screen RateLimited does not override agy:idle.
        let mut agy = Tracker::default();
        assert_eq!(
            agy.apply_hook("agy:idle", None),
            Some((AgentKind::Agy, AgentStatus::Idle))
        );
        assert_eq!(
            agy.observe(Some((AgentKind::Agy, AgentStatus::RateLimited))),
            None
        );
        assert_eq!(
            agy.apply_hook("agy:rate_limited", None),
            Some((AgentKind::Agy, AgentStatus::RateLimited))
        );
        assert_eq!(
            agy.apply_hook("agy:error", Some("RESOURCE_EXHAUSTED")),
            None
        );
        assert_eq!(
            agy.apply_hook("agy:working", None),
            Some((AgentKind::Agy, AgentStatus::Working))
        );

        // OpenCode plugin rate_limited is authoritative.
        let mut oc = Tracker::default();
        assert_eq!(
            oc.apply_hook("opencode:rate_limited", None),
            Some((AgentKind::Opencode, AgentStatus::RateLimited))
        );
        assert_eq!(
            oc.observe(Some((AgentKind::Opencode, AgentStatus::Idle))),
            None
        );
    }
}
