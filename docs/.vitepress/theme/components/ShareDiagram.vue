<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Item, Layout } from '../drawing'

// Share: the example agent `reviewer` reaches a teammate three ways, a Git
// repository, an OCI registry, and a package file, and whichever way it came,
// the teammate approves it once. The badges match the page's numbered list.
const agent = { title: 'reviewer', lines: ['the agent project'], key: true }
const channels = [
  { title: 'Git repository', lines: [{ mono: 'github.com/acme/agents' }], send: [{ mono: 'git push' }], get: [{ mono: 'pandra run' }, { mono: 'github.com/acme/agents/reviewer' }] },
  { title: 'OCI registry', lines: [{ mono: 'ghcr.io/acme/reviewer' }], send: [{ mono: 'pandra push' }, { mono: 'ghcr.io/acme/reviewer' }], get: [{ mono: 'pandra run' }, { mono: 'ghcr.io/acme/reviewer:0.1.0' }] },
  { title: 'Package file', lines: [{ mono: 'reviewer.agent.tar' }], send: [{ mono: 'pandra build -o' }, { mono: 'reviewer.agent.tar' }], get: [{ mono: 'pandra agent load' }, { mono: './reviewer.agent.tar' }] },
]
const teammate = { title: "A teammate's run", lines: ['on their own harness'] }

// Content column: the project at the top left, a channel per row, and the
// teammate's run at the bottom right, where the three ways meet.
const rows = [126, 214, 302]
const wide: Layout = {
  w: 720,
  h: 430,
  items: [
    { k: 'box', x: 0, y: 0, w: 190, h: 56, ...agent },
    ...channels.flatMap((c, i): Item[] => {
      const y = rows[i]
      const last = i === channels.length - 1
      return [
        {
          k: 'arrow',
          pts: last ? [[40, 56], [40, y], [240, y]] : [[40, y], [240, y]],
          label: c.send,
          lx: 140,
          ly: y - (c.send.length === 2 ? 34 : 18),
          anchor: 'middle',
          badge: i + 1,
          bx: 64,
          by: y,
        },
        { k: 'box', x: 240, y: y - 28, w: 210, h: 56, title: c.title, lines: c.lines },
        { k: 'arrow', pts: [[450, y], [690, y]], join: true, label: c.get, lx: 570, ly: y - 34, anchor: 'middle' },
      ]
    }),
    { k: 'arrow', pts: [[690, rows[0]], [690, 392], [640, 392]], badge: 4, bx: 690, by: 350, label: 'approved once', lx: 674, ly: 354, anchor: 'end' },
    { k: 'box', x: 420, y: 364, w: 220, h: 56, ...teammate },
  ],
}

// A phone: the channels one under another, the project's line down the left
// and the teammate's down the right.
const top = 96
const block = 158
const narrow: Layout = {
  w: 340,
  h: top + block * 3 + 70,
  items: [
    { k: 'box', x: 0, y: 0, w: 190, h: 56, ...agent },
    ...channels.flatMap((c, i): Item[] => {
      const y = top + i * block
      const mid = y + 40 + 28
      const last = i === channels.length - 1
      return [
        { k: 'text', x: 48, y: y + 14, text: c.send[0] },
        ...(c.send[1] ? [{ k: 'text' as const, x: 48, y: y + 30, text: c.send[1] }] : []),
        { k: 'arrow', pts: last ? [[14, 56], [14, mid], [48, mid]] : [[14, mid], [48, mid]], badge: i + 1, bx: 14, by: y + 22 },
        { k: 'box', x: 48, y: y + 40, w: 260, h: 56, title: c.title, lines: c.lines },
        { k: 'arrow', pts: [[290, y + 96], [290, y + 136], [326, y + 136]], join: true, label: c.get, lx: 280, ly: y + 114, anchor: 'end' },
      ]
    }),
    { k: 'arrow', pts: [[326, top + 136], [326, top + block * 3 + 36], [240, top + block * 3 + 36]], badge: 4, bx: 326, by: top + block * 3 - 4 },
    { k: 'text', x: 312, y: top + block * 3, text: 'approved once', anchor: 'end', muted: true },
    { k: 'box', x: 0, y: top + block * 3 + 8, w: 240, h: 56, ...teammate },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
