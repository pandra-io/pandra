<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Item, Layout, Line } from '../drawing'

// Run: one session of the example agent `reviewer`, time flowing down. A run
// creates the session, a resume adds a second run to it, the logs show both,
// and a remove ends it. The badges match the page's numbered list.
type Lanes = { you: number; pandra: number; harness: number }
type Size = Lanes & { run: Line[]; resume: Line[]; noteW: number; runW: number; end: number }

const draw = ({ you, pandra, harness, run, resume, noteW, runW, end }: Size): Item[] => {
  let s = 0
  const send = (y: number, label: Line[], badge: number): Item => ({
    k: 'arrow',
    pts: [[you, y], [pandra - 6, y]],
    label,
    lx: you + 18,
    ly: y - 10 - (label.length - 1) * 16,
    badge,
    bx: you,
    by: y,
    step: s++,
  })
  const reply = (y: number, from: number, label: string): Item => ({ k: 'arrow', pts: [[from, y], [you + 2, y]], back: true, label, lx: you + 18, ly: y - 8, step: s++ })
  const start = (y: number, label: string): Item => ({ k: 'arrow', pts: [[pandra + 6, y], [harness, y]], label, lx: (pandra + harness) / 2, ly: y - 8, anchor: 'middle', step: s++ })
  const runBox = (y: number, title: string): Item => ({ k: 'box', x: harness - runW / 2, y, w: runW, h: 30, title, center: true, step: s - 1 })
  const r1 = run.length * 16
  const r2 = resume.length * 16
  return [
    { k: 'lane', x: you, y1: 30, y2: end, title: 'You' },
    { k: 'lane', x: pandra, y1: 30, y2: end, title: 'Pandra' },
    { k: 'lane', x: harness, y1: 30, y2: end, title: 'Claude Code' },
    // The session lives on Pandra's lane from the run that creates it to its removal.
    { k: 'box', x: pandra - 5, y: 64 + r1, w: 10, h: end - 88 - r1, key: true, step: 1 },
    send(54 + r1, run, 1),
    { k: 'box', x: pandra - noteW / 2, y: 70 + r1, w: noteW, h: 46, title: 'session ab26', lines: ['workspace: this directory'], key: true, center: true, step: s - 1 },
    start(146 + r1, 'starts the agent'),
    runBox(156 + r1, 'run 1'),
    reply(214 + r1, harness, 'the review, in review.md'),
    send(266 + r1 + r2, resume, 2),
    start(300 + r1 + r2, 'same conversation'),
    runBox(310 + r1 + r2, 'run 2'),
    reply(368 + r1 + r2, harness, 'the answer'),
    send(420 + r1 + r2, [{ mono: 'pandra logs ab26' }], 3),
    reply(452 + r1 + r2, pandra - 6, 'what runs 1 and 2 did'),
    send(504 + r1 + r2, [{ mono: 'pandra session remove ab26' }], 4),
    { k: 'text', x: pandra + 14, y: 530 + r1 + r2, text: 'session removed', muted: true, step: s - 1 },
  ]
}

const wide: Layout = {
  w: 720,
  h: 608,
  items: draw({
    you: 16,
    pandra: 520,
    harness: 660,
    run: [{ mono: 'pandra run github.com/pandra-io/pandra/examples/reviewer > review.md' }],
    resume: [{ mono: 'pandra resume ab26 --prompt "Also check the error handling."' }],
    noteW: 190,
    runW: 80,
    end: 556 + 32,
  }),
}

const narrow: Layout = {
  w: 340,
  h: 672,
  items: draw({
    you: 14,
    pandra: 200,
    harness: 296,
    run: [{ mono: 'pandra run github.com/pandra-io/pandra/' }, { mono: 'examples/reviewer > review.md' }],
    resume: [{ mono: 'pandra resume ab26 --prompt' }, { mono: '"Also check the error handling."' }],
    noteW: 172,
    runW: 64,
    end: 556 + 48 + 32 + 16,
  }),
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" sequence />
</template>
