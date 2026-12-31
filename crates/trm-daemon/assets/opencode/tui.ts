// Reports what this OpenCode TUI is doing to the trm pane it runs in.
//
// Written by trm-daemon next to its socket and loaded only into the TUIs trm launches, through
// OPENCODE_CLI_CONFIG_CONTENT. It runs in the terminal process, so it inherits the pane's
// TRM_* variables that `trm hook` and `trm statusline` authenticate with.
import { spawn } from "node:child_process"
import { randomBytes } from "node:crypto"
import {
  closeSync,
  constants,
  fsyncSync,
  lstatSync,
  mkdirSync,
  openSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs"
import { join } from "node:path"

const POLL_MS = 200
const MAX_EXPORTED_MESSAGES = 200
const MAX_TEXT_CHARS = 32 * 1024
const MAX_DETAIL_CHARS = 2048
const MAX_JSONL_BYTES = 1024 * 1024
const SAFE_SESSION_ID = /^[A-Za-z0-9._][A-Za-z0-9._-]{0,127}$/

function isSafeSessionId(id: string): boolean {
  return id !== "." && id !== ".." && SAFE_SESSION_ID.test(id)
}

function truncate(text: string, maxChars: number): string {
  return text.length > maxChars ? text.slice(0, maxChars) : text
}

function readArray(value: any): any[] {
  if (Array.isArray(value)) return value
  if (value && Array.isArray(value.data)) return value.data
  return []
}

function sanitizePart(part: any): Record<string, any> | null {
  if (!part || typeof part !== "object" || typeof part.type !== "string") return null
  if (part.type === "text" && typeof part.text === "string") {
    const trimmed = part.text.trim()
    return trimmed ? { type: "text", text: truncate(trimmed, MAX_TEXT_CHARS) } : null
  }
  if (part.type === "tool" || part.type === "tool-invocation" || part.type === "tool_use") {
    const name =
      typeof part.tool === "string"
        ? part.tool
        : typeof part.name === "string"
          ? part.name
          : typeof part.toolName === "string"
            ? part.toolName
            : "tool"
    const st = part.state && typeof part.state === "object" ? part.state : undefined
    const rawInput = st?.input ?? part.input ?? part.args
    let input: any = undefined
    if (rawInput && typeof rawInput === "object") {
      try {
        const serialized = JSON.stringify(rawInput)
        if (serialized.length <= MAX_DETAIL_CHARS) {
          input = rawInput
        } else {
          input = { preview: truncate(serialized, MAX_DETAIL_CHARS) }
        }
      } catch {
        // Omit non-serializable input.
      }
    }
    const status = typeof st?.status === "string" ? truncate(st.status, 32) : undefined
    const errText =
      typeof st?.error === "string" && st.error.trim()
        ? truncate(st.error.trim(), MAX_DETAIL_CHARS)
        : st?.error === true
          ? true
          : undefined
    const outText =
      !input && typeof st?.output === "string" && st.output.trim()
        ? truncate(st.output.trim(), MAX_DETAIL_CHARS)
        : undefined
    return {
      type: "tool",
      tool: truncate(name, 128),
      ...(part.is_error === true ? { is_error: true } : {}),
      state: {
        ...(status ? { status } : {}),
        ...(input !== undefined ? { input } : {}),
        ...(errText !== undefined ? { error: errText } : {}),
        ...(outText !== undefined ? { output: outText } : {}),
      },
    }
  }
  return null
}

function collectTranscriptLines(context: any, sessionId: string): string | null {
  try {
    const rawMessages =
      context.data?.message?.list?.(sessionId) ??
      context.data?.session?.messages?.(sessionId)
    const messages = readArray(rawMessages)
    if (!messages.length) return null

    const tail = messages.slice(-MAX_EXPORTED_MESSAGES)
    const lines: string[] = []
    for (const entry of tail) {
      if (!entry || typeof entry !== "object") continue
      const info = entry.info && typeof entry.info === "object" ? entry.info : entry
      const msgId = typeof info.id === "string" ? info.id : undefined
      const role = typeof info.role === "string" ? info.role : undefined
      if (!role) continue

      let rawParts = readArray(entry.parts)
      if (!rawParts.length && msgId && context.data?.part?.list) {
        rawParts = readArray(context.data.part.list(msgId))
      }

      const record: Record<string, any> = {
        role,
        timestamp: info.time?.created ?? info.created_at ?? info.timestamp ?? undefined,
      }
      if (rawParts.length) {
        const parts = rawParts.map(sanitizePart).filter((p): p is Record<string, any> => p !== null)
        if (!parts.length) continue
        record.parts = parts
      } else if (typeof info.text === "string" && info.text.trim()) {
        record.text = truncate(info.text.trim(), MAX_TEXT_CHARS)
      } else if (typeof info.content === "string" && info.content.trim()) {
        record.text = truncate(info.content.trim(), MAX_TEXT_CHARS)
      } else {
        continue
      }
      lines.push(JSON.stringify(record))
    }
    if (!lines.length) return null

    // Keep the newest lines within MAX_JSONL_BYTES so trm-daemon's 1 MiB tail read always parses cleanly.
    const kept: string[] = []
    let bytes = 0
    for (let i = lines.length - 1; i >= 0; i--) {
      const lineBytes = Buffer.byteLength(lines[i], "utf8") + 1
      if (lineBytes > MAX_JSONL_BYTES) continue
      if (bytes + lineBytes > MAX_JSONL_BYTES) break
      kept.push(lines[i])
      bytes += lineBytes
    }
    if (!kept.length) return null
    kept.reverse()
    return `${kept.join("\n")}\n`
  } catch {
    return null
  }
}

function writePrivateTranscript(transcriptDir: string, id: string, jsonl: string): boolean {
  try {
    mkdirSync(transcriptDir, { recursive: true, mode: 0o700 })
    const dirStat = lstatSync(transcriptDir)
    if (dirStat.isSymbolicLink() || !dirStat.isDirectory() || (dirStat.mode & 0o077) !== 0) {
      return false
    }
    const target = join(transcriptDir, `${id}.jsonl`)
    const tmp = `${target}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`
    const flags =
      constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | (constants.O_NOFOLLOW ?? 0)
    const fd = openSync(tmp, flags, 0o600)
    try {
      writeFileSync(fd, jsonl, "utf8")
      fsyncSync(fd)
    } catch (err) {
      try {
        closeSync(fd)
      } catch {}
      try {
        unlinkSync(tmp)
      } catch {}
      throw err
    }
    closeSync(fd)
    try {
      renameSync(tmp, target)
    } catch (err) {
      try {
        unlinkSync(tmp)
      } catch {}
      throw err
    }
    return true
  } catch {
    return false
  }
}

export default {
  id: "trm.status",
  setup(context: any) {
    const trm: string = context.options.trm
    const transcriptDir: string | undefined =
      typeof context.options?.transcriptDir === "string" && context.options.transcriptDir
        ? context.options.transcriptDir
        : undefined
    const auto = process.argv.includes("--auto")
    let sentStatus = ""
    let sentLine = ""
    let writtenTranscript = ""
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
      const statuses = family.map((s) => session.status(s))
      const rateLimitRe = /rate.?limit|quota|too many requests|resource.?exhausted|429/i
      const rateLimited = family.some((s, i) => {
        const st = statuses[i]
        if (st && typeof st === "object") {
          if (st.type === "retry" && rateLimitRe.test(String(st.message ?? ""))) return true
        }
        const err = session.error?.(s) ?? session.get?.(s)?.error
        return err ? rateLimitRe.test(typeof err === "string" ? err : JSON.stringify(err)) : false
      })
      const running = family.filter((_, i) => {
        const st = statuses[i]
        return st === "running" || (st && typeof st === "object" && st.type === "busy")
      })
      // A parent that runs a subagent in the foreground is busy itself.
      const parentRunning = running.some((s) => !session.get(s)?.parentID)
      const status = waiting
        ? "waiting_approval"
        : rateLimited
          ? "rate_limited"
          : parentRunning
            ? "working"
            : running.length
              ? "waiting_subagents"
              : "idle"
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

      if (transcriptDir && id && isSafeSessionId(id)) {
        const jsonl = collectTranscriptLines(context, id)
        if (jsonl && jsonl !== writtenTranscript) {
          if (writePrivateTranscript(transcriptDir, id, jsonl)) {
            writtenTranscript = jsonl
          }
        }
      }
    }

    const timer = setInterval(poll, POLL_MS)
    return () => clearInterval(timer)
  },
}
