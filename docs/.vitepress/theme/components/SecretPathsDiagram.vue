<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout } from '../drawing'

// The two ways a secret reaches the harness: an agent's variable or a local
// MCP server's value in an environment variable, as the real value; a
// target's credential or a remote MCP server's header as a placeholder, which
// Pandra's proxy replaces only in requests to the origin that should receive
// it. The badges match the page's numbered list.
const store = { title: 'Your secret store', lines: ['such as 1Password'] }
const variable = { title: 'Agent variable', lines: ['local MCP server', 'holds the real value'] }
const proxied = { title: 'Target credential', lines: ['remote MCP header', 'holds a placeholder'] }
const proxy = { title: "Pandra's proxy", lines: ['holds the value'], key: true }
const origin = { title: 'Provider API', lines: ['or the MCP server', 'gets the value'] }
const label = 'The harness'

// Content column: the harness on the left, the store and the proxy in the
// middle, and the origin that receives the value on the right.
const wide: Layout = {
  w: 720,
  h: 256,
  items: [
    { k: 'group', x: 0, y: 0, w: 224, h: 252, label },
    { k: 'box', x: 14, y: 32, w: 196, h: 92, ...variable },
    { k: 'box', x: 14, y: 146, w: 196, h: 92, ...proxied },
    { k: 'box', x: 300, y: 50, w: 170, h: 56, ...store },
    { k: 'arrow', pts: [[300, 78], [210, 78]], label: 'the value', lx: 255, ly: 66, anchor: 'middle', badge: 1, bx: 255, by: 92 },
    { k: 'arrow', pts: [[385, 106], [385, 154]], label: 'the value', lx: 403, ly: 134, badge: 2, bx: 385, by: 130 },
    { k: 'arrow', pts: [[210, 192], [300, 192]], label: 'a placeholder', lx: 255, ly: 180, anchor: 'middle', badge: 3, bx: 255, by: 206 },
    { k: 'box', x: 300, y: 154, w: 170, h: 76, ...proxy },
    { k: 'arrow', pts: [[470, 192], [550, 192]], label: 'the value', lx: 510, ly: 180, anchor: 'middle', badge: 4, bx: 510, by: 206 },
    { k: 'box', x: 550, y: 146, w: 170, h: 92, ...origin },
  ],
}

// A phone: the store at the top, the harness under it, then the proxy and the
// origin; the store feeds the proxy along the right edge, past the harness.
const narrow: Layout = {
  w: 340,
  h: 600,
  items: [
    { k: 'box', x: 0, y: 0, w: 220, h: 56, ...store },
    { k: 'arrow', pts: [[180, 56], [180, 128]], label: 'the value', lx: 166, ly: 80, anchor: 'end', badge: 1, bx: 180, by: 76 },
    { k: 'group', x: 0, y: 96, w: 290, h: 250, label },
    { k: 'box', x: 14, y: 128, w: 262, h: 92, ...variable },
    { k: 'box', x: 14, y: 240, w: 262, h: 92, ...proxied },
    { k: 'arrow', pts: [[220, 28], [320, 28], [320, 424], [200, 424]], label: 'the value', lx: 306, ly: 82, anchor: 'end', badge: 2, bx: 320, by: 78 },
    { k: 'arrow', pts: [[60, 332], [60, 386]], label: 'a placeholder', lx: 78, ly: 372, badge: 3, bx: 60, by: 366 },
    { k: 'box', x: 0, y: 386, w: 200, h: 76, ...proxy },
    { k: 'arrow', pts: [[60, 462], [60, 504]], label: 'the value', lx: 78, ly: 488, badge: 4, bx: 60, by: 484 },
    { k: 'box', x: 0, y: 504, w: 200, h: 92, ...origin },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
