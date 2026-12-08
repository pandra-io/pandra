<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Item, Layout } from '../drawing'

// A guild: the repository `app` names four members in pandra-guild.toml,
// `pandra guild lock` pins the remote ones, and a teammate who clones the
// repository runs `reviewer` by name. The badges match the page's first
// numbered list.
const members = [
  { title: { mono: 'implementer' }, lines: [{ mono: 'agents/implementer' }] },
  { title: { mono: 'security-reviewer' }, lines: [{ mono: 'agents/security-reviewer' }] },
  { title: { mono: 'reviewer' }, lines: [{ mono: 'ghcr.io/acme/reviewer:1.2.0' }] },
  { title: { mono: 'release-notes' }, lines: [{ mono: 'github.com/acme/agents' }] },
]
const lock = { title: { mono: 'pandra-guild.lock' }, lines: ['pins reviewer and release-notes'] }
const run = { title: 'reviewer 1.2.0', lines: ['the pinned package', 'approved once'], key: true }
const lockCmd = { mono: 'pandra guild lock' }
const runCmd = { mono: 'pandra guild run reviewer' }

const wide: Layout = {
  w: 720,
  h: 316,
  items: [
    { k: 'group', x: 0, y: 0, w: 486, h: 316, label: 'Repository app' },
    { k: 'box', x: 14, y: 32, w: 458, h: 164, title: { mono: 'pandra-guild.toml' } },
    ...members.map((m, i): Item => ({ k: 'box', x: 26 + (i % 2) * 222, y: 66 + Math.floor(i / 2) * 60, w: 212, h: 54, ...m })),
    { k: 'arrow', pts: [[120, 196], [120, 248]], label: lockCmd, lx: 138, ly: 226, badge: 1, bx: 120, by: 222 },
    { k: 'box', x: 14, y: 248, w: 250, h: 54, ...lock },
    { k: 'arrow', pts: [[264, 275], [546, 275]], label: runCmd, lx: 375, ly: 261, anchor: 'middle', badge: 2, bx: 506, by: 275 },
    { k: 'group', x: 530, y: 190, w: 190, h: 126, label: "A teammate's clone" },
    { k: 'box', x: 546, y: 222, w: 160, h: 80, ...run },
  ],
}

const narrow: Layout = {
  w: 340,
  h: 610,
  items: [
    { k: 'group', x: 0, y: 0, w: 340, h: 430, label: 'Repository app' },
    { k: 'box', x: 14, y: 32, w: 312, h: 284, title: { mono: 'pandra-guild.toml' } },
    ...members.map((m, i): Item => ({ k: 'box', x: 26, y: 66 + i * 62, w: 288, h: 54, ...m })),
    { k: 'arrow', pts: [[100, 316], [100, 362]], label: lockCmd, lx: 118, ly: 343, badge: 1, bx: 100, by: 339 },
    { k: 'box', x: 14, y: 362, w: 312, h: 54, ...lock },
    { k: 'arrow', pts: [[100, 416], [100, 516]], label: runCmd, lx: 118, ly: 461, badge: 2, bx: 100, by: 457 },
    { k: 'group', x: 0, y: 484, w: 340, h: 126, label: "A teammate's clone" },
    { k: 'box', x: 14, y: 516, w: 312, h: 80, ...run },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
