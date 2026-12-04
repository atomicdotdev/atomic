/** Normalize a host's per-shell session variable at execution time, after the
 * host has assembled the child environment. Never modify process.env. */
export function sessionEnvironmentCommand(command: string, shell: string, variable: string): string {
  if (!/^[A-Z][A-Z0-9_]*$/.test(variable)) throw new Error("Invalid session environment variable")
  const name = shell.replaceAll("\\", "/").split("/").pop()?.replace(/\.exe$/i, "").toLowerCase()
  if (name === "pwsh" || name === "powershell") {
    return `$env:ATOMIC_SESSION_ID = $env:${variable}\n${command}`
  }
  if (name === "cmd") return `@set "ATOMIC_SESSION_ID=%${variable}%"\r\n${command}`
  if (["sh", "bash", "zsh", "dash", "ksh", "ash"].includes(name ?? "")) {
    return `export ATOMIC_SESSION_ID="\${${variable}-}"\n${command}`
  }
  // Unknown shells must not receive guessed syntax. The adapter clears ambient
  // context, so an explicit --session-id is required for work start instead.
  return command
}
