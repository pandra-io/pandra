<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Item, Layout, Line } from '../drawing'

// A quest, time flowing down: the step `implement`, its checks `code` and
// `security`, a send-back, the check that runs again, and the step
// `release-note`, whose answer is the quest's output. The badges match the
// numbered list under the diagram on the quests overview.
type Size = { lanes: number[]; titles: (string | string[])[]; top: number; command: Line[]; boxW: number[] }

const draw = ({ lanes, titles, top, command, boxW }: Size): { items: Item[]; end: number } => {
  const [you, impl, rev, sec, notes] = lanes
  let s = 0
  let y = top
  const items: Item[] = []
  const box = (lane: number, title: string, w: number) => items.push({ k: 'box', x: lanes[lane] - w / 2, y, w, h: 30, title, center: true, step: s - 1 })
  const arrow = (from: number, to: number, label: string, more: Partial<Item & { k: 'arrow' }> = {}) => {
    const back = from > to
    items.push({
      k: 'arrow',
      pts: [[from + (back ? -6 : 6), y], [to + (back ? 6 : -6), y]],
      label,
      lx: (from + to) / 2,
      ly: y - 13,
      anchor: 'middle',
      back,
      step: s++,
      ...more,
    })
  }

  // 1: the quest starts its first step.
  y += command.length * 16
  items.push({ k: 'arrow', pts: [[you, y], [impl - 6, y]], label: command, lx: you + 18, ly: y - 10 - (command.length - 1) * 16, badge: 1, bx: you, by: y, step: s++ })
  y += 12
  box(1, 'implement', boxW[0])
  // 2: both checks review the step's output.
  y += 66
  arrow(impl, rev, 'check code', { badge: 2, bx: impl + 22, by: y })
  y += 38
  arrow(impl, sec, 'check security')
  y += 40
  arrow(rev, impl, 'approved')
  y += 38
  arrow(sec, impl, 'changes requested')
  // 3: the step runs again, and only the check that asked for changes runs again.
  y += 12
  box(1, 'implement', boxW[0])
  items.push({ k: 'badge', x: impl + boxW[0] / 2 + 16, y: y + 15, n: 3, step: s - 1 })
  y += 66
  arrow(impl, sec, 'check security')
  y += 38
  arrow(sec, impl, 'approved')
  // 4: the next step writes the quest's output.
  y += 40
  arrow(impl, notes, 'next step', { badge: 4, bx: impl + 22, by: y })
  y += 12
  box(4, 'release-note', boxW[1])
  y += 70
  arrow(notes, you, "the release note, the quest's output")

  const end = y + 24
  return {
    items: [...lanes.map((x, i): Item => ({ k: 'lane', x, y1: top - 26, y2: end, title: titles[i] })), ...items],
    end,
  }
}

const command = { mono: 'pandra quest run change --prompt "Add --json to app list."' }
const w = draw({
  lanes: [16, 150, 330, 500, 650],
  titles: ['You', 'implementer', 'reviewer', 'security-reviewer', 'release-notes'],
  top: 56,
  command: [command],
  boxW: [96, 104],
})
const wide: Layout = { w: 720, h: w.end + 16, items: w.items }

const n = draw({
  lanes: [14, 86, 164, 232, 290],
  titles: ['You', 'implementer', 'reviewer', ['security-', 'reviewer'], ['release-', 'notes']],
  top: 72,
  command: [{ mono: 'pandra quest run change' }, { mono: '--prompt "Add --json to app list."' }],
  boxW: [80, 96],
})
const narrow: Layout = { w: 340, h: n.end + 16, items: n.items }
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" sequence />
</template>
