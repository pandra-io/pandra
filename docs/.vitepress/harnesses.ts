// The harnesses Pandra supports, in one place: config.mts builds the
// Harnesses group of the guide's sidebar from this list, so adding a harness
// is one line here and one page under docs/harnesses/. An experimental
// harness's sidebar item carries the experimental mark.
export const harnesses: readonly { name: string; id: string; experimental?: boolean }[] = [
  { name: 'Claude Code', id: 'claude-code' },
  { name: 'Codex', id: 'codex' },
  { name: 'Pi', id: 'pi' },
  { name: 'Antigravity', id: 'antigravity', experimental: true },
]
