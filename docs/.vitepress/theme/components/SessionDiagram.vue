<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout, Line } from '../drawing'

// What a session is: the commands that create one, the runs it holds, and
// what it keeps from one run to the next. The badges match the page's
// numbered list.
const creates: Line[] = [{ mono: 'pandra run' }, { mono: 'pandra run --detach' }, { mono: 'pandra guild run' }]
const run = (n: number) => ({ title: `run ${n}`, lines: ['one start of the harness'] })
const kept = {
  title: 'Kept between runs',
  lines: ['the workspace', 'the conversation, in the', 'harness home', 'the agent and its harness'],
  key: true,
}

// Content column: the commands on the left, the session on the right with
// its runs beside what it keeps.
const wide: Layout = {
  w: 720,
  h: 236,
  items: [
    { k: 'group', x: 250, y: 0, w: 470, h: 236, label: 'Session' },
    { k: 'arrow', pts: [[0, 68], [270, 68]], label: creates, lx: 0, ly: 20, badge: 1, bx: 225, by: 68 },
    { k: 'box', x: 270, y: 40, w: 200, h: 56, ...run(1) },
    { k: 'arrow', pts: [[300, 96], [300, 170]], label: { mono: 'pandra resume ab26' }, lx: 316, ly: 137, badge: 2, bx: 300, by: 133 },
    { k: 'box', x: 270, y: 170, w: 200, h: 56, ...run(2) },
    { k: 'box', x: 490, y: 78, w: 210, h: 110, ...kept },
    { k: 'badge', x: 700, y: 78, n: 3 },
  ],
}

// A phone: the commands above the session, and the runs and what the session
// keeps one under the other.
const narrow: Layout = {
  w: 340,
  h: 462,
  items: [
    { k: 'group', x: 0, y: 112, w: 340, h: 350, label: 'Session' },
    { k: 'arrow', pts: [[150, 62], [150, 144]], label: creates, lx: 0, ly: 14, badge: 1, bx: 150, by: 92 },
    { k: 'box', x: 14, y: 144, w: 312, h: 56, ...run(1) },
    { k: 'arrow', pts: [[40, 200], [40, 264]], label: { mono: 'pandra resume ab26' }, lx: 58, ly: 236, badge: 2, bx: 40, by: 232 },
    { k: 'box', x: 14, y: 264, w: 312, h: 56, ...run(2) },
    { k: 'box', x: 14, y: 336, w: 312, h: 110, ...kept },
    { k: 'badge', x: 326, y: 336, n: 3 },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
