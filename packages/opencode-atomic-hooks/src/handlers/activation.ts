/** Register callbacks immediately; start capture only once the repository exists.
 * Call activate from the adapter's per-session serialized queue. */
export function createDeferredActivation(options: {
  ready: () => boolean
  begin: (session_id: string, prompt: Record<string, unknown>) => Promise<void>
}) {
  const prompts = new Map<string, Record<string, unknown>>()
  let enabled = false
  const ready = () => {
    if (!enabled) enabled = options.ready()
    return enabled
  }
  return {
    ready,
    remember(session_id: string, prompt: Record<string, unknown>) {
      prompts.set(session_id, prompt)
    },
    async activate(session_id: string) {
      if (!ready()) return false
      // Keep the prompt if lifecycle publication fails, so a retry observes the
      // same input rather than inventing an empty or another session's prompt.
      await options.begin(session_id, prompts.get(session_id) ?? {})
      prompts.delete(session_id)
      return true
    },
    forget(session_id: string) {
      prompts.delete(session_id)
    },
  }
}
