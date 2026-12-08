<script setup lang="ts">
import Diagram from './Diagram.vue'
import type { Layout } from '../drawing'

// A run in a microVM, in the order the user meets it: the command on the
// Mac starts a Linux VM, the Mac's workspace is shared into the VM at the
// same path, and the agent's connections leave through Pandra on the Mac,
// which lets through only the allowed destinations and adds the credentials.
// The VM, a group inside the Mac that holds what runs in it, is the figure's
// point. The badges match the page's numbered list.
const terminal = 'Terminal'
const agent = { title: 'Agent', lines: ['and its harness'] }
const shared = { title: 'Workspace', lines: [{ mono: '~/src/app' }] }
const workspace = { title: 'Workspace', lines: [{ mono: '~/src/app' }, 'and the prepared files'] }
const pandra = { title: 'Pandra', lines: ['allowed destinations only', 'adds the credentials'] }
const internet = { title: 'Internet', lines: ['allowed destinations'] }
const mac = 'Your Mac'
const vm = 'Linux VM'

// Content column: the terminal above the VM, the workspace and Pandra on the
// Mac beside it, and the Internet outside the Mac, on the right. In the VM,
// its disk on the left, the shared workspace beside the Mac's, and the agent
// beside Pandra.
const wide: Layout = {
  w: 720,
  h: 332,
  items: [
    { k: 'group', x: 0, y: 0, w: 552, h: 332, label: mac },
    {
      k: 'box',
      x: 16,
      y: 36,
      w: 320,
      h: 76,
      title: terminal,
      lines: [{ mono: 'pandra run github.com/acme/reviewer@v1.2.0' }, { mono: '--backend vm' }],
    },
    { k: 'arrow', pts: [[60, 112], [60, 150]], label: 'starts', lx: 78, ly: 135, badge: 1, bx: 60, by: 131 },
    { k: 'group', x: 16, y: 150, w: 320, h: 166, label: vm, key: true },
    { k: 'box', x: 32, y: 180, w: 132, h: 124, title: 'Disk', lines: ["the session's own", 'kept for resume'] },
    { k: 'box', x: 176, y: 180, w: 144, h: 56, ...shared },
    { k: 'box', x: 176, y: 248, w: 144, h: 56, ...agent },
    { k: 'box', x: 380, y: 36, w: 156, h: 76, ...workspace },
    { k: 'arrow', pts: [[458, 112], [458, 208], [320, 208]], label: 'shared', lx: 470, ly: 164, badge: 2, bx: 458, by: 160 },
    { k: 'box', x: 380, y: 238, w: 156, h: 76, ...pandra },
    { k: 'arrow', pts: [[320, 276], [380, 276]], badge: 3, bx: 358, by: 276 },
    { k: 'arrow', pts: [[536, 276], [584, 276]], badge: 4, bx: 560, by: 276 },
    { k: 'box', x: 584, y: 238, w: 136, h: 76, ...internet },
  ],
}

// A phone: the terminal, the VM, the workspace, and Pandra one under the
// other, the connections down the right side to Pandra, and the Internet
// below the Mac. In the VM, its disk above the shared workspace and the agent.
const narrow: Layout = {
  w: 340,
  h: 684,
  items: [
    { k: 'group', x: 0, y: 0, w: 340, h: 576, label: mac },
    {
      k: 'box',
      x: 14,
      y: 32,
      w: 312,
      h: 92,
      title: terminal,
      lines: [{ mono: 'pandra run \\' }, { mono: 'github.com/acme/reviewer@v1.2.0 \\' }, { mono: '--backend vm' }],
    },
    { k: 'arrow', pts: [[60, 124], [60, 172]], label: 'starts', lx: 78, ly: 152, badge: 1, bx: 60, by: 148 },
    { k: 'group', x: 14, y: 172, w: 312, h: 164, label: vm, key: true },
    { k: 'box', x: 30, y: 200, w: 280, h: 56, title: 'Disk', lines: ["the session's own, kept for resume"] },
    { k: 'box', x: 30, y: 268, w: 136, h: 56, ...shared },
    { k: 'box', x: 174, y: 268, w: 136, h: 56, ...agent },
    { k: 'box', x: 14, y: 376, w: 196, h: 76, ...workspace },
    { k: 'arrow', pts: [[60, 376], [60, 324]], label: 'shared', lx: 78, ly: 354, badge: 2, bx: 60, by: 350 },
    { k: 'arrow', pts: [[290, 324], [290, 484]], badge: 3, bx: 290, by: 420 },
    { k: 'box', x: 14, y: 484, w: 312, h: 76, ...pandra },
    { k: 'arrow', pts: [[60, 560], [60, 624]], badge: 4, bx: 60, by: 596 },
    { k: 'box', x: 0, y: 624, w: 340, h: 60, ...internet },
  ],
}
</script>

<template>
  <Diagram :wide="wide" :narrow="narrow" />
</template>
