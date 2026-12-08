<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Item, Layout } from '../drawing'

// A target: `claude-work` holds a harness, a provider, a model, an effort,
// and a login. The harness runs the version that [harnesses.claude-code]
// pins, and the login names the logical secret claude-work-token, which lives
// in the OS keychain. The badges match the page's numbered list.
const rows = [
  { title: 'Harness', lines: [{ mono: 'claude-code' }] },
  { title: 'Provider', lines: [{ mono: 'anthropic' }] },
  { title: 'Model', lines: [{ mono: 'claude-opus-5-5' }] },
  { title: 'Effort', lines: [{ mono: 'high' }] },
  { title: 'Login', lines: [{ mono: 'subscription' }], key: true },
]
const pin = { title: { mono: '[harnesses.claude-code]' }, lines: ['version 2.1.317'] }
const secret = { title: 'Logical secret', lines: [{ mono: 'claude-work-token' }] }
const store = { title: 'OS keychain', lines: ['service pandra'] }
const label = 'Target claude-work'
const rowY = (i: number) => 32 + i * 66

// Content column: the target's keys down the left, and what two of them
// point at on the right.
const wide: Layout = {
  w: 720,
  h: 456,
  items: [
    { k: 'group', x: 0, y: 0, w: 300, h: 366, label },
    ...rows.map((r, i): Item => ({ k: 'box', x: 14, y: rowY(i), w: 272, h: 56, ...r })),
    { k: 'arrow', pts: [[286, rowY(0) + 28], [440, rowY(0) + 28]], label: 'runs this version', lx: 372, ly: rowY(0) + 18, anchor: 'middle', badge: 1, bx: 310, by: rowY(0) + 28 },
    { k: 'box', x: 440, y: rowY(0), w: 280, h: 56, ...pin },
    { k: 'arrow', pts: [[286, rowY(4) + 28], [440, rowY(4) + 28]], label: 'names', lx: 372, ly: rowY(4) + 18, anchor: 'middle', badge: 2, bx: 310, by: rowY(4) + 28 },
    { k: 'box', x: 440, y: rowY(4), w: 280, h: 56, ...secret },
    { k: 'arrow', pts: [[580, rowY(4) + 56], [580, 396]], label: 'lives in', lx: 598, ly: 378, badge: 3, bx: 580, by: 374 },
    { k: 'box', x: 440, y: 396, w: 280, h: 56, ...store },
  ],
}

// A phone: the pinned version above the target, the secret and its store
// below it, each joined by a short line down.
const top = 100
const narrow: Layout = {
  w: 340,
  h: 660,
  items: [
    { k: 'box', x: 0, y: 0, w: 340, h: 56, ...pin },
    { k: 'arrow', pts: [[230, top + rowY(0)], [230, 56]], label: 'runs this version', lx: 216, ly: 82, anchor: 'end', badge: 1, bx: 230, by: 78 },
    { k: 'group', x: 0, y: top, w: 340, h: 366, label },
    ...rows.map((r, i): Item => ({ k: 'box', x: 14, y: top + rowY(i), w: 312, h: 56, ...r })),
    { k: 'arrow', pts: [[170, top + rowY(4) + 56], [170, 500]], label: 'names', lx: 188, ly: 486, badge: 2, bx: 170, by: 482 },
    { k: 'box', x: 0, y: 500, w: 340, h: 56, ...secret },
    { k: 'arrow', pts: [[170, 556], [170, 600]], label: 'lives in', lx: 188, ly: 582, badge: 3, bx: 170, by: 578 },
    { k: 'box', x: 0, y: 600, w: 340, h: 56, ...store },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
