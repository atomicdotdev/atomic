import { describe, expect, test } from "bun:test"
import { createSessionShellHandler } from "../handlers/shell"
import { sessionEnvironmentCommand } from "../handlers/session-context"

describe("agent-neutral session context", () => {
  test("the normalization helper accepts any adapter's source variable", () => {
    expect(sessionEnvironmentCommand("run", "/bin/sh", "HOST_SESSION_ID"))
      .toBe('export ATOMIC_SESSION_ID="${HOST_SESSION_ID-}"\nrun')
    expect(() => sessionEnvironmentCommand("run", "sh", "bad;command")).toThrow()
  })

  test("uses the selected shell syntax and does not guess unknown shells", () => {
    expect(sessionEnvironmentCommand("run", "C:\\Windows\\System32\\cmd.exe", "HOST_SESSION_ID"))
      .toBe('@set "ATOMIC_SESSION_ID=%HOST_SESSION_ID%"\r\nrun')
    expect(sessionEnvironmentCommand("run", "pwsh", "HOST_SESSION_ID"))
      .toBe("$env:ATOMIC_SESSION_ID = $env:HOST_SESSION_ID\nrun")
    expect(sessionEnvironmentCommand("run", "powershell.exe", "HOST_SESSION_ID"))
      .toBe("$env:ATOMIC_SESSION_ID = $env:HOST_SESSION_ID\nrun")
    expect(sessionEnvironmentCommand("run", "unknown-shell", "HOST_SESSION_ID")).toBe("run")
  })

  test.skipIf(process.platform === "win32")("uses session context injected after the hook, independently per child", async () => {
    const hook = createSessionShellHandler()
    const results = await Promise.all(["session-one", "session-two"].map(async (session) => {
      const event = { command: 'printf "%s\\n" "$ATOMIC_SESSION_ID"\nprintf "%s" "$ATOMIC_SESSION_ID"', shell: "/bin/sh", env: { ATOMIC_SESSION_ID: "stale-parent" } as Record<string, string> }
      hook(event)
      expect(event.env.OPENCODE_SESSION_ID).toBeUndefined()
      const child = Bun.spawn([event.shell, "-c", event.command], {
        // The host assembles this session-specific value only at spawn time.
        env: { ...process.env, ...event.env, OPENCODE_SESSION_ID: session },
        stdout: "pipe", stderr: "pipe",
      })
      expect(await child.exited).toBe(0)
      return new Response(child.stdout).text()
    }))
    expect(results).toEqual(["session-one\nsession-one", "session-two\nsession-two"])
  })

  test.skipIf(process.platform === "win32")("missing host identity cannot reuse a parent session and preserves exit status", () => {
    const hook = createSessionShellHandler()
    const event = { command: 'test -z "$ATOMIC_SESSION_ID" || exit 99\nexit 7', shell: "/bin/sh", env: { ATOMIC_SESSION_ID: "stale-parent" } as Record<string, string> }
    hook(event)
    const env = { ...process.env, ...event.env }
    delete env.OPENCODE_SESSION_ID
    const child = Bun.spawnSync([event.shell, "-c", event.command], { env })
    expect(child.exitCode).toBe(7)
  })
})
