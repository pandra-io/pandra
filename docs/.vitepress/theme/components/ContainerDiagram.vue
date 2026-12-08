<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout } from '../drawing'

// An agent in a container image: `pandra sync` prepares everything while the
// image builds, `docker run` starts the prepared agent offline, and the
// secrets, the workspace, and the prompt arrive only at that start. The
// badges match the page's numbered list.
const project = { title: 'Agent project', lines: [{ mono: 'pandra.toml' }, { mono: 'pandra.lock' }] }
const image = { title: 'Image', lines: ['the package', 'the harness', 'the agent environment'], key: true }
const container = { title: 'Container', lines: [{ mono: 'pandra run --offline' }] }
const start = { title: 'Given at start', lines: ['secrets, workspace,', 'and prompt'] }

// Content column: the project, the image, and the container from left to
// right, with what the container gets at start below it.
const wide: Layout = {
  w: 720,
  h: 236,
  items: [
    { k: 'box', x: 0, y: 17, w: 150, h: 76, ...project },
    { k: 'arrow', pts: [[150, 55], [250, 55]], label: { mono: 'pandra sync' }, lx: 200, ly: 43, anchor: 'middle', badge: 1, bx: 200, by: 69 },
    { k: 'box', x: 250, y: 0, w: 180, h: 110, ...image },
    { k: 'arrow', pts: [[430, 55], [530, 55]], label: { mono: 'docker run' }, lx: 480, ly: 43, anchor: 'middle', badge: 2, bx: 480, by: 69 },
    { k: 'box', x: 530, y: 17, w: 190, h: 76, ...container },
    { k: 'arrow', pts: [[625, 160], [625, 93]], badge: 3, bx: 625, by: 128 },
    { k: 'box', x: 530, y: 160, w: 190, h: 76, ...start },
  ],
}

// A phone: the same four boxes one under the other.
const narrow: Layout = {
  w: 340,
  h: 496,
  items: [
    { k: 'box', x: 0, y: 0, w: 240, h: 76, ...project },
    { k: 'arrow', pts: [[60, 76], [60, 132]], label: { mono: 'pandra sync' }, lx: 78, ly: 108, badge: 1, bx: 60, by: 104 },
    { k: 'box', x: 0, y: 132, w: 240, h: 100, ...image },
    { k: 'arrow', pts: [[60, 232], [60, 288]], label: { mono: 'docker run' }, lx: 78, ly: 264, badge: 2, bx: 60, by: 260 },
    { k: 'box', x: 0, y: 288, w: 240, h: 76, ...container },
    { k: 'arrow', pts: [[60, 420], [60, 364]], badge: 3, bx: 60, by: 392 },
    { k: 'box', x: 0, y: 420, w: 240, h: 76, ...start },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
