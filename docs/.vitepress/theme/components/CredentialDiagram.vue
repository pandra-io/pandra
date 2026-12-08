<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout } from '../drawing'

// A target's credential through Pandra's proxy: Pandra reads the token from
// the OS keychain, the harness holds only a placeholder, and the proxy puts
// the token in place of the placeholder only in requests to the provider's
// API. The badges match the page's numbered list.
const store = { title: 'OS keychain', lines: [{ mono: 'claude-work-token' }] }
const harness = { title: { mono: 'claude-code' }, lines: [{ mono: 'CLAUDE_CODE_OAUTH_TOKEN' }, 'holds a placeholder'] }
const proxy = { title: "Pandra's proxy", lines: ['holds the token'], key: true }
const api = { title: { mono: 'api.anthropic.com' }, lines: ['gets the token'] }
const other = { title: 'Any other host', lines: ['gets the placeholder'] }

// Content column: the store above the proxy, and a request from left to
// right through the proxy, which passes the placeholder on to other hosts.
const wide: Layout = {
  w: 720,
  h: 330,
  items: [
    { k: 'box', x: 280, y: 0, w: 170, h: 56, ...store },
    { k: 'arrow', pts: [[365, 56], [365, 120]], label: 'read at start', lx: 383, ly: 92, badge: 1, bx: 365, by: 88 },
    { k: 'box', x: 0, y: 120, w: 210, h: 76, ...harness },
    { k: 'arrow', pts: [[210, 158], [280, 158]], label: 'request', lx: 245, ly: 146, anchor: 'middle', badge: 2, bx: 245, by: 172 },
    { k: 'box', x: 280, y: 120, w: 170, h: 76, ...proxy },
    { k: 'arrow', pts: [[450, 158], [530, 158]], label: 'the token', lx: 490, ly: 146, anchor: 'middle', badge: 3, bx: 490, by: 172 },
    { k: 'box', x: 530, y: 120, w: 190, h: 76, ...api },
    { k: 'arrow', pts: [[365, 196], [365, 290], [530, 290]], back: true, label: 'the placeholder', lx: 448, ly: 280, anchor: 'middle', badge: 4, bx: 365, by: 243 },
    { k: 'box', x: 530, y: 262, w: 190, h: 56, ...other },
  ],
}

// A phone: the request runs down the left; the store feeds the proxy along
// the right edge, past the harness.
const narrow: Layout = {
  w: 340,
  h: 456,
  items: [
    { k: 'box', x: 0, y: 0, w: 220, h: 56, ...store },
    { k: 'arrow', pts: [[220, 28], [318, 28], [318, 272], [200, 272]], label: 'read at start', lx: 302, ly: 82, anchor: 'end', badge: 1, bx: 318, by: 78 },
    { k: 'box', x: 0, y: 96, w: 280, h: 76, ...harness },
    { k: 'arrow', pts: [[60, 172], [60, 236]], label: 'request', lx: 78, ly: 208, badge: 2, bx: 60, by: 204 },
    { k: 'box', x: 0, y: 236, w: 200, h: 76, ...proxy },
    { k: 'arrow', pts: [[40, 312], [40, 376]], label: 'the token', lx: 58, ly: 362, badge: 3, bx: 40, by: 344 },
    { k: 'box', x: 0, y: 376, w: 160, h: 76, ...api },
    { k: 'arrow', pts: [[150, 312], [150, 336], [260, 336], [260, 376]], back: true, badge: 4, bx: 205, by: 336 },
    { k: 'box', x: 176, y: 376, w: 164, h: 76, ...other },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
