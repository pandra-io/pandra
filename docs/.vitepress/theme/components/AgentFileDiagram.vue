<script setup lang="ts">
import { ref } from 'vue'
import PandraSymbol from './PandraSymbol.vue'
import { useLoop } from '../loop'

// An agent's pandra.toml in an editor, with a terminal below it: pandra init
// makes the file, and each pandra add writes one table to it, marked as an
// addition, as in a diff. The editor has room for the whole file from the
// start, as an editor does. The commands print what the built binary prints.
// The last step is the whole story.
const captions = [
  'pandra init writes a pandra.toml with the agent’s name and instructions',
  'pandra add takes a skill’s address, writes its table, and pins it in pandra.lock',
  'pandra add --mcp takes a server’s name in the MCP Registry and writes that too',
]
const el = ref<HTMLElement | null>(null)
const { step, live, waiting } = useLoop(el, [3200, 4200, 5400])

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
// Where each line stands among those its step writes, so they arrive in turn.
const order = lines.map((l, i) => lines.slice(0, i).filter((m) => m.at === l.at).length)

// What the terminal shows at each step: the command, then what it printed.
const runs = [
  { command: 'pandra init --name reviewer', output: 'Created pandra.toml for agent reviewer' },
  {
    command: 'pandra add github.com/obra/superpowers/skills/brainstorming@v7.0.2',
    output: 'Added `[skills.brainstorming]` to pandra.toml and updated pandra.lock.',
  },
  {
    command: 'pandra add --mcp io.github.github/github-mcp-server',
    output: 'Added `[mcp-servers.github]` to pandra.toml and updated pandra.lock.',
  },
]
</script>

<template>
  <figure
    ref="el"
    class="af"
    :class="{ 'is-live': live, 'is-waiting': waiting, 'is-fresh': step === 0 }"
    aria-label="pandra init --name reviewer writes a pandra.toml with the agent's name and instructions; pandra add github.com/obra/superpowers/skills/brainstorming@v7.0.2 writes a [skills.brainstorming] table, and pandra add --mcp io.github.github/github-mcp-server writes an [mcp-servers.github] table; each updates pandra.lock"
  >
    <div class="af-window" aria-hidden="true">
      <div class="af-tab"><span class="af-name"><PandraSymbol />pandra.toml</span></div>
<pre class="af-code"><code><span
  v-for="(l, i) in lines"
  :key="i"
  class="af-line"
  :class="{ 'is-init': l.at === 0, 'is-shown': l.at <= step, 'is-new': l.at === step }"
  :style="{ '--j': order[i] }"
><span class="af-gutter"><span class="af-mark">+</span>{{ i + 1 }}</span><span class="af-text"><template v-for="([cls, text], j) in l.segs" :key="j"><span v-if="cls" :class="cls">{{ text }}</span><template v-else>{{ text }}</template></template>{{ '\n' }}</span></span></code></pre>

      <!-- Every step's lines take the same cell, so the longest sets the height. -->
      <div class="af-term">
        <div v-for="(r, s) in runs" :key="s" class="af-run" :class="{ 'is-current': s === step }">
          <p class="af-cmd"><span class="af-p">$ </span><template v-for="(part, j) in r.command.split(/(?<=\/)/)" :key="j"><wbr v-if="j" />{{ part }}</template></p>
          <p class="af-out">{{ r.output }}</p>
        </div>
      </div>
    </div>

    <!-- Every caption takes the same cell, so the longest sets the height. -->
    <figcaption class="af-caption" aria-hidden="true">
      <span v-for="(c, s) in captions" :key="s" :class="{ 'is-current': s === step }">{{ c }}</span>
    </figcaption>
  </figure>
</template>
