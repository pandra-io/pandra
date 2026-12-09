<script setup lang="ts">
import { ref } from 'vue'
import PandraSymbol from './PandraSymbol.vue'
import { useLoop } from '../loop'

const el = ref<HTMLElement | null>(null)
const { step, select } = useLoop(el, [3200, 4200, 5400])

type Seg = [cls: '' | 'k' | 's' | 't', text: string]
const k = (key: string, value: string): Seg[] => [['k', key], ['', ' = '], ['s', `"${value}"`]]
const lines: { at: number; segs: Seg[] }[] = [
  { at: 0, segs: k('name', 'reviewer') },
  { at: 0, segs: k('version', '0.1.0') },
  { at: 0, segs: k('description', 'Add your description here') },
  { at: 0, segs: [] },
  { at: 0, segs: [['t', '[[instructions]]']] },
  { at: 0, segs: k('path', 'instructions.md') },
  { at: 1, segs: [] },
  { at: 1, segs: [['t', '[skills.brainstorming]']] },
  { at: 1, segs: k('git', 'https://github.com/obra/superpowers') },
  { at: 1, segs: k('path', 'skills/brainstorming') },
  { at: 1, segs: k('tag', 'v7.0.2') },
  { at: 2, segs: [] },
  { at: 2, segs: [['t', '[mcp-servers.github]']] },
  { at: 2, segs: k('registry', 'io.github.github/github-mcp-server') },
  { at: 2, segs: k('version', '1.4.0') },
  { at: 2, segs: k('method', 'remote') },
]

const commands = [
  'pandra init --name reviewer',
  'pandra add github.com/obra/superpowers/skills/brainstorming@v7.0.2',
  'pandra add --mcp io.github.github/github-mcp-server',
]
</script>

<template>
  <figure
    ref="el"
    class="af"
    aria-label="pandra init --name reviewer writes a pandra.toml with the agent's name and instructions; pandra add github.com/obra/superpowers/skills/brainstorming@v7.0.2 writes a [skills.brainstorming] table, and pandra add --mcp io.github.github/github-mcp-server writes an [mcp-servers.github] table; each updates pandra.lock"
  >
    <div class="af-window">
      <div class="af-tab" aria-hidden="true"><span class="af-name"><PandraSymbol />pandra.toml</span></div>
<pre class="af-code" aria-hidden="true"><code><span
  v-for="(l, i) in lines"
  :key="i"
  class="af-line"
  :class="{ 'is-current': l.at === step }"
><span class="af-gutter">{{ i + 1 }}</span><span class="af-text"><template v-for="([cls, text], j) in l.segs" :key="j"><span v-if="cls" :class="cls">{{ text }}</span><template v-else>{{ text }}</template></template>{{ '\n' }}</span></span></code></pre>
      <div class="af-term">
        <button type="button" @mouseenter="select(s, $event)" @focus="select(s, $event)" @click="select(s, $event)" v-for="(command, s) in commands" :key="s" class="af-cmd" :class="{ 'is-current': s === step }"><span class="af-p">$ </span><template v-for="(part, j) in command.split(/(?<=\/)/)" :key="j"><wbr v-if="j" />{{ part }}</template></button>
      </div>
    </div>
  </figure>
</template>
