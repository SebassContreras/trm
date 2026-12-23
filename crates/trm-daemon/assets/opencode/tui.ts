// Reports what this OpenCode TUI is doing to the trm pane it runs in.
//
// Written by trm-daemon next to its socket and loaded only into the TUIs trm launches, through
// OPENCODE_CLI_CONFIG_CONTENT. It runs in the terminal process, so it inherits the pane's
// TRM_* variables that `trm hook` and `trm statusline` authenticate with.
import { spawn } from "node:child_process"

const POLL_MS = 200

export default {
  id: "trm.status",
  setup(context: any) {
    const trm: string = context.options.trm
    const auto = process.argv.includes("--auto")
    let sentStatus = ""
    let sentLine = ""
    // One `trm` at a time, so reports reach the daemon in order.
    let queue: Promise<void> = Promise.resolve()

    const report = (args: string[], input = "") => {
      queue = queue.then(
        () =>
          new Promise<void>((resolve) => {
            const child = spawn(trm, args, { stdio: ["pipe", "ignore", "ignore"] })
            child.on("error", () => resolve())
            child.on("close", () => resolve())
            child.stdin.on("error", () => {})
            child.stdin.end(input)
          }),
      )
    }

    const poll = () => {
      const route = context.ui.router.current()
      const id: string | undefined = route.type === "session" ? route.sessionID : undefined
      const session = context.data.session
      // Subagents run in child sessions, and their prompts are shown in the parent.
      const family: string[] = id ? [...new Set([id, ...(session.family(id) ?? [])])] : []

      const waiting = family.some(
        (s) => session.permission.list(s)?.length || session.form.list(s)?.length,
      )
      const running = family.some((s) => session.status(s) === "running")
      const status = waiting ? "waiting_approval" : running ? "working" : "idle"
      if (status !== sentStatus) {
        sentStatus = status
        report(["hook", `opencode:${status}`])
      }

      const model = context.ui.model.current()
      if (!model && !id) return
      const location = model ? (context.location ?? context.data.location.default()) : undefined
      const known = model
        ? context.data.location.model
            .list(location)
            ?.find((m: any) => m.id === model.modelID && m.providerID === model.providerID)
        : undefined
      const agent = id ? session.get(id)?.agent : undefined
      const line = JSON.stringify({
        ...(model
          ? {
              model: {
                display_name: known?.name ?? model.modelID,
                effort: context.ui.model.variant.current?.(),
              },
              cycle_mode: agent && agent !== "build" ? agent : auto ? "auto" : undefined,
            }
          : {}),
        ...(id ? { session_id: id } : {}),
      })
      if (line !== sentLine) {
        sentLine = line
        report(["statusline", "--agent", "opencode"], line)
      }
    }

    const timer = setInterval(poll, POLL_MS)
    return () => clearInterval(timer)
  },
}
