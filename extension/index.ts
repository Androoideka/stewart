/**
 * agent-sandbox pi extension — the two host tools.
 *
 *   host-bash      → fence-runner (bash): the fenced host shell
 *                    (ro host, rw project, no network, $HOME invisible)
 *   elevated-bash  → elevation-waiter (Rust): the human-gated host shell
 *
 * A thin adapter: each tool's execute() spawns the corresponding host-side
 * runner and streams its output back. The built-in `bash` tool is routed
 * to the project container via shellPath (agent-shell) and is not touched
 * here; the standard host file tools are not active (defaultTools: ["bash"]).
 *
 * elevation-waiter exit-code contract (agent-elevation-gate repo):
 *   0  approved, command succeeded
 *   N  approved, command exited N
 *   3  denied (the text carries the human's reason)
 *   4  cancelled / gate unavailable
 */
import { spawn } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const home = process.env.HOME ?? "";
const FENCE_RUNNER = process.env.AGENT_SANDBOX_FENCE_RUNNER ?? `${home}/.local/bin/fence-runner`;
const WAITER = process.env.AGENT_SANDBOX_WAITER ?? `${home}/.local/bin/elevation-waiter`;

// Model-facing output limits (mirror the built-in bash tool: tail kept).
const MAX_LINES = 2000;
const MAX_BYTES = 50 * 1024;

type Details = { output: string; exit_code?: number | null };

interface RunnerResult {
  text: string;
  exitCode: number | null;
  spawnError?: string;
}

/** Spawn a host-side runner, streaming merged stdout+stderr back. */
function run(
  cmd: string,
  args: string[],
  signal: AbortSignal | undefined,
  onUpdate?: (partial: { content: { type: "text"; text: string }[]; details: Details }) => void,
): Promise<RunnerResult> {
  return new Promise((resolve) => {
    let child: ReturnType<typeof spawn>;
    try {
      child = spawn(cmd, args, { stdio: ["ignore", "pipe", "pipe"] });
    } catch (err) {
      resolve({ text: `failed to spawn ${cmd}: ${String(err)}`, exitCode: null, spawnError: String(err) });
      return;
    }
    let out = "";
    let lastPush = 0;
    let settled = false;
    const finish = (r: RunnerResult) => {
      if (!settled) {
        settled = true;
        resolve(r);
      }
    };
    const push = (force: boolean) => {
      if (!onUpdate) return;
      const now = Date.now();
      if (!force && now - lastPush < 100) return;
      lastPush = now;
      onUpdate({ content: [{ type: "text", text: out }], details: { output: out } });
    };
    const onAbort = () => {
      try {
        child.kill("SIGKILL");
      } catch {
        // already dead
      }
    };
    if (signal) {
      if (signal.aborted) onAbort();
      else signal.addEventListener("abort", onAbort, { once: true });
    }
    child.stdout?.on("data", (d: Buffer) => {
      out += d.toString("utf8");
      push(false);
    });
    child.stderr?.on("data", (d: Buffer) => {
      out += d.toString("utf8");
      push(false);
    });
    child.on("error", (err) =>
      finish({ text: `failed to spawn ${cmd}: ${err.message}`, exitCode: null, spawnError: err.message }),
    );
    child.on("close", (code) => {
      if (signal) signal.removeEventListener("abort", onAbort);
      push(true);
      finish({ text: out, exitCode: code });
    });
  });
}

/** Keep the tail, like the built-in bash tool (full output stays in details). */
function modelFacingText(full: string): string {
  if (Buffer.byteLength(full, "utf8") <= MAX_BYTES && full.split("\n").length <= MAX_LINES) return full;
  const tail = full.split("\n").slice(-MAX_LINES).join("\n");
  return `[output truncated — showing last ${MAX_LINES} lines]\n${tail}`;
}

function toolResult(res: RunnerResult, exitLine: (code: number) => string) {
  let text = res.text;
  if (res.exitCode !== null && res.exitCode !== 0) {
    const line = exitLine(res.exitCode);
    if (line) text = text ? `${text}\n${line}` : line;
  }
  if (!text) text = res.spawnError ?? "(no output)";
  return {
    content: [{ type: "text", text: modelFacingText(text) }],
    details: { output: res.text, exit_code: res.exitCode } satisfies Details,
    isError: res.exitCode !== 0,
  };
}

export default function (pi: ExtensionAPI) {
  pi.registerTool({
    name: "host-bash",
    label: "Host Bash (fenced)",
    description: [
      "Execute a shell command on the host inside a read-only fence.",
      "The project directory is readable and writable at its real path; everything else on the host is read-only reference (system files, docs, data disks).",
      "No network: curl, wget, git clone all fail. $HOME and /root are invisible.",
      "Reserved first word: `fetch <pkg> [<pkg> …]` installs Arch packages into the container without approval — the only command that reaches the network.",
      "Writes outside the project require elevated-bash.",
    ].join(" "),
    parameters: Type.Object({
      command: Type.String({ description: "The shell command to run (pipes, redirects, all of it)" }),
    }),
    execute: async (_toolCallId, { command }, signal, onUpdate, ctx) => {
      const res = await run(FENCE_RUNNER, [ctx.cwd, "--", command], signal, onUpdate);
      return toolResult(res, (code) => `Command exited with code ${code}`);
    },
  });

  pi.registerTool({
    name: "elevated-bash",
    label: "Elevated Bash (human-approved)",
    description: [
      "Execute a shell command on the host with full access (no fence), after human approval.",
      "A human must approve via desktop notification or the `elevated` CLI; this call blocks until the human decides.",
      "If the caller times out or dies, the request is cancelled — re-issue if still needed.",
      "Pass a one-line `reason` (shown to the human). Set `sudo: true` only when the command actually needs root; the human's password is then supplied via askpass, never by the agent.",
    ].join(" "),
    parameters: Type.Object({
      command: Type.String({ description: "The shell command to run on the host" }),
      sudo: Type.Optional(
        Type.Boolean({ description: "Run via sudo (default false)" }),
      ),
      reason: Type.String({ description: "One-line justification shown to the human in the notification" }),
    }),
    execute: async (_toolCallId, { command, sudo, reason }, signal, onUpdate, ctx) => {
      const args = ["--command", command, "--reason", reason ?? "", "--cwd", ctx.cwd];
      if (sudo) args.push("--sudo");
      const res = await run(WAITER, args, signal, onUpdate);
      // 3 = denied, 4 = cancelled/gate error: the waiter's text already
      // carries the denial + reason or the failure; no exit-code line.
      return toolResult(res, (code) =>
        code === 3 || code === 4 ? "" : `Elevated command exited with code ${code}`,
      );
    },
  });
}