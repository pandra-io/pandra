<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Item, Layout } from '../drawing'

// One agent package on four harnesses: `pandra run` prepares a harness home
// from the package, and `--harness` chooses the program that runs it. The
// badges match the page's numbered list.
const pkg = { title: 'Agent package', lines: [{ mono: 'acme/reviewer@v1.2.0' }], key: true }
const home = { title: 'Harness home', lines: ['skills, instructions,', 'and MCP servers'] }
const harnesses = [
  { title: 'Claude Code', lines: [{ mono: '--harness claude-code' }] },
  { title: 'Codex', lines: [{ mono: '--harness codex' }] },
  { title: 'Pi', lines: [{ mono: '--harness pi' }] },
  { title: 'Antigravity', lines: [{ mono: '--harness antigravity' }] },
]

// Content column: the package, the home, and the four harnesses fanning out
// to the right from the middle line, mid.
const rows = [40, 120, 200, 280]
const mid = 160
const wide: Layout = {
  w: 720,
  h: 312,
  items: [
    { k: 'box', x: 0, y: mid - 38, w: 190, h: 76, ...pkg },
    { k: 'arrow', pts: [[190, mid], [280, mid]], label: { mono: 'pandra run' }, lx: 235, ly: mid - 12, anchor: 'middle', badge: 1, bx: 235, by: mid + 14 },
    { k: 'box', x: 280, y: mid - 38, w: 170, h: 76, ...home },
    ...harnesses.flatMap((h, i): Item[] => [
      { k: 'arrow', pts: [[450, mid], [500, mid], [500, rows[i]], [530, rows[i]]], ...(i === 0 ? { badge: 2, bx: 472, by: mid } : {}) },
      { k: 'box', x: 530, y: rows[i] - 28, w: 190, h: 56, ...h },
    ]),
  ],
}

// A phone: the package and the home one under the other, and the harnesses
// stacked below, joined by a line down the left.
const top = 220
const narrow: Layout = {
  w: 340,
  h: top + (harnesses.length - 1) * 76 + 56,
  items: [
    { k: 'box', x: 0, y: 0, w: 240, h: 56, ...pkg },
    { k: 'arrow', pts: [[60, 56], [60, 112]], label: { mono: 'pandra run' }, lx: 78, ly: 88, badge: 1, bx: 60, by: 84 },
    { k: 'box', x: 0, y: 112, w: 240, h: 76, ...home },
    ...harnesses.flatMap((h, i): Item[] => {
      const y = top + i * 76
      return [
        { k: 'arrow', pts: [[30, 188], [30, y + 28], [60, y + 28]], ...(i === 0 ? { badge: 2, bx: 30, by: 206 } : {}) },
        { k: 'box', x: 60, y, w: 280, h: 56, ...h },
      ]
    }),
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
