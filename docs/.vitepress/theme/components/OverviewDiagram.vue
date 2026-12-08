<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout } from '../drawing'

// The Overview: the files a repository has today become one agent, which runs
// on Claude Code here and, pushed to a repository, on a teammate's harness.
// The badges match the page's numbered list.
const repo = 'github.com/you/code-reviewer'
const today = [
  { title: { mono: 'CLAUDE.md' }, lines: ['instructions'] },
  { title: { mono: '.claude/skills/' }, lines: ['a skill'] },
  { title: { mono: '.mcp.json' }, lines: ['MCP servers'] },
]
const agent = { title: 'code-reviewer', lines: [{ mono: 'pandra.toml' }, { mono: 'pandra.lock' }], key: true }
const claude = { title: 'Claude Code', lines: ['its own configuration', 'your ~/.claude untouched'] }
const remote = { title: 'Git repository', lines: [{ mono: repo }] }
const teammate = { title: 'Codex', lines: ["on a teammate's machine", 'approved once'] }
const init = [{ mono: 'pandra init' }, { mono: 'pandra add' }]

const wide: Layout = {
  w: 720,
  h: 382,
  items: [
    { k: 'group', x: 0, y: 0, w: 170, h: 196, label: 'Your files today' },
    ...today.map((t, i) => ({ k: 'box' as const, x: 12, y: 32 + i * 54, w: 146, h: 46, ...t })),
    { k: 'arrow', pts: [[170, 98], [260, 98]], label: init, lx: 215, ly: 68, anchor: 'middle', badge: 1, bx: 215, by: 98 },
    { k: 'box', x: 260, y: 63, w: 140, h: 70, ...agent },
    { k: 'arrow', pts: [[400, 98], [500, 98]], label: { mono: 'pandra run .' }, lx: 450, ly: 84, anchor: 'middle', badge: 2, bx: 450, by: 98 },
    { k: 'box', x: 500, y: 58, w: 220, h: 80, ...claude },
    { k: 'arrow', pts: [[330, 133], [330, 197], [500, 197]], label: { mono: 'git push' }, lx: 415, ly: 183, anchor: 'middle', badge: 3, bx: 415, by: 197 },
    { k: 'box', x: 500, y: 170, w: 220, h: 54, ...remote },
    { k: 'arrow', pts: [[610, 224], [610, 300]], label: { mono: `pandra run ${repo}` }, lx: 594, ly: 266, anchor: 'end', badge: 4, bx: 610, by: 262 },
    { k: 'box', x: 500, y: 300, w: 220, h: 80, ...teammate },
  ],
}

const narrow: Layout = {
  w: 340,
  h: 702,
  items: [
    { k: 'group', x: 0, y: 0, w: 340, h: 196, label: 'Your files today' },
    ...today.map((t, i) => ({ k: 'box' as const, x: 12, y: 32 + i * 54, w: 316, h: 46, ...t })),
    { k: 'arrow', pts: [[95, 196], [95, 262]], label: init, lx: 113, ly: 225, badge: 1, bx: 95, by: 229 },
    { k: 'box', x: 20, y: 262, w: 150, h: 70, ...agent },
    { k: 'arrow', pts: [[95, 332], [95, 392]], label: { mono: 'pandra run .' }, lx: 113, ly: 366, badge: 2, bx: 95, by: 362 },
    { k: 'box', x: 0, y: 392, w: 200, h: 80, ...claude },
    { k: 'arrow', pts: [[170, 297], [300, 297], [300, 500]], label: { mono: 'git push' }, lx: 235, ly: 283, anchor: 'middle', badge: 3, bx: 235, by: 297 },
    { k: 'box', x: 0, y: 500, w: 340, h: 54, ...remote },
    { k: 'arrow', pts: [[40, 554], [40, 620]], label: { mono: `pandra run ${repo}` }, lx: 58, ly: 591, badge: 4, bx: 40, by: 587 },
    { k: 'box', x: 0, y: 620, w: 240, h: 80, ...teammate },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
