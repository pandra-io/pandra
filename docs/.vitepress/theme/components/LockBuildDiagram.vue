<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout } from '../drawing'

// Locking and building: `pandra lock` pins the sources pandra.toml names in
// pandra.lock, and `pandra build` combines both with the local files into a
// package in the store. The badges match the page's numbered list.
const toml = { title: { mono: 'pandra.toml' }, lines: ['where each part comes from'] }
const local = { title: { mono: 'instructions.md' }, lines: ['a local file'] }
const lock = { title: { mono: 'pandra.lock' }, lines: ['what each source pinned to'] }
const pkg = { title: 'reviewer 0.1.0', lines: ['instructions', 'skill ponytail-review', 'MCP server context7', 'named by its digest'], key: true }

const wide: Layout = {
  w: 720,
  h: 252,
  items: [
    { k: 'group', x: 0, y: 0, w: 400, h: 252, label: 'Agent project' },
    { k: 'box', x: 14, y: 34, w: 200, h: 54, ...toml },
    { k: 'box', x: 226, y: 34, w: 160, h: 54, ...local },
    { k: 'arrow', pts: [[114, 88], [114, 184]], label: { mono: 'pandra lock' }, lx: 132, ly: 140, badge: 1, bx: 114, by: 136 },
    { k: 'box', x: 14, y: 184, w: 200, h: 54, ...lock },
    { k: 'arrow', pts: [[400, 126], [500, 126]], label: { mono: 'pandra build' }, lx: 450, ly: 112, anchor: 'middle', badge: 2, bx: 450, by: 126 },
    { k: 'group', x: 500, y: 0, w: 220, h: 252, label: 'Your store' },
    { k: 'box', x: 514, y: 70, w: 192, h: 112, ...pkg },
  ],
}

const narrow: Layout = {
  w: 340,
  h: 518,
  items: [
    { k: 'group', x: 0, y: 0, w: 340, h: 300, label: 'Agent project' },
    { k: 'box', x: 14, y: 34, w: 312, h: 54, ...toml },
    { k: 'arrow', pts: [[110, 88], [110, 172]], label: { mono: 'pandra lock' }, lx: 128, ly: 134, badge: 1, bx: 110, by: 130 },
    { k: 'box', x: 14, y: 172, w: 312, h: 54, ...lock },
    { k: 'box', x: 14, y: 234, w: 312, h: 54, ...local },
    { k: 'arrow', pts: [[110, 300], [110, 364]], label: { mono: 'pandra build' }, lx: 128, ly: 336, badge: 2, bx: 110, by: 332 },
    { k: 'group', x: 0, y: 364, w: 340, h: 154, label: 'Your store' },
    { k: 'box', x: 14, y: 392, w: 312, h: 112, ...pkg },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
