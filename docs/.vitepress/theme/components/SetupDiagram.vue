<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'
import PandraSymbol from './PandraSymbol.vue'
import { harnessLogos } from '../harness-logos'
import { useLoop } from '../loop'

// Your setup's files lie spread over ~/.claude and the repository, and a
// session loads them all into its context. The few only a review needs move
// out of your setup into an agent, and the rest close up: your setup is
// smaller. pandra run loads only the agent's files, and claude no longer
// loads them. Each item lifts off the file it comes from. The last step is
// the whole story.
const captions = [
  'claude loads every file of your setup into each session’s context',
  'The files only a review needs move out of your setup into an agent, reviewer',
  'pandra run loads only the agent’s files, and claude no longer loads them',
]
const el = ref<HTMLElement | null>(null)
const { step, live, waiting } = useLoop(el, [4600, 4400, 6000])
const picking = computed(() => step.value === 1)
const pandra = computed(() => step.value === 2)

const claudeCode = harnessLogos.find((h) => h.name === 'Claude Code')?.svg ?? ''

type Kind = 'doc' | 'skill' | 'server' | 'command'
const kindIcon: Record<Kind, string> = {
  doc: icons.fileText,
  skill: icons.puzzlePiece,
  server: icons.plugs,
  command: icons.terminalWindow,
}

// Your files, scattered: each one's nudge and tilt, whether a review needs
// it, and whether it moves to the agent whole. .mcp.json gives up only its
// jira server and keeps the rest.
const pile: { key: string; path: string; kind: Kind; x: number; y: number; r: number; needed?: boolean; moves?: boolean }[] = [
  { key: 'home-md', path: '~/.claude/CLAUDE.md', kind: 'doc', x: 2, y: 0, r: -4 },
  { key: 'commit', path: 'skills/commit', kind: 'skill', x: 18, y: 8, r: 5 },
  { key: 'code-review', path: 'skills/code-review', kind: 'skill', x: 4, y: 2, r: 3, needed: true, moves: true },
  { key: 'mcp', path: '.mcp.json', kind: 'server', x: 22, y: 4, r: 3, needed: true },
  { key: 'review-md', path: 'rules/review.md', kind: 'doc', x: 6, y: 6, r: -3, needed: true, moves: true },
  { key: 'standup', path: 'commands/standup.md', kind: 'command', x: 0, y: 2, r: -2 },
  { key: 'issue-triage', path: 'skills/issue-triage', kind: 'skill', x: 10, y: 4, r: -3, needed: true, moves: true },
  { key: 'deploy', path: 'skills/deploy', kind: 'skill', x: 26, y: 8, r: 6 },
  { key: 'repo-md', path: 'CLAUDE.md', kind: 'doc', x: 8, y: 2, r: 2 },
]

// The agent's files, in order, and the file of yours each is taken from: the
// review rules become its instructions.
const agent: { key: string; path: string; kind: Kind; from: string }[] = [
  { key: 'a-instructions', path: 'instructions.md', kind: 'doc', from: 'review-md' },
  { key: 'a-code-review', path: 'skills/code-review', kind: 'skill', from: 'code-review' },
  { key: 'a-issue-triage', path: 'skills/issue-triage', kind: 'skill', from: 'issue-triage' },
  { key: 'a-jira', path: 'jira', kind: 'server', from: 'mcp' },
]

// What each session loads, and the file each item comes from: claude's, which
// stays loaded while the agent takes its files, and pandra run's.
type Load = { name: string; kind: Kind; from: string; needed?: boolean }
const loads: Load[][] = [
  [
    { name: '~/.claude/CLAUDE.md', kind: 'doc', from: 'home-md' },
    { name: 'CLAUDE.md', kind: 'doc', from: 'repo-md' },
    { name: 'review.md', kind: 'doc', from: 'review-md', needed: true },
    { name: 'commit', kind: 'skill', from: 'commit' },
    { name: 'code-review', kind: 'skill', from: 'code-review', needed: true },
    { name: 'issue-triage', kind: 'skill', from: 'issue-triage', needed: true },
    { name: 'deploy', kind: 'skill', from: 'deploy' },
    { name: 'linear', kind: 'server', from: 'mcp' },
    { name: 'jira', kind: 'server', from: 'mcp', needed: true },
    { name: 'standup', kind: 'command', from: 'standup' },
  ],
  agent.map((a) => ({ name: a.path.replace(/^skills\//, ''), kind: a.kind, from: a.key })),
]
const layer = computed(() => (pandra.value ? 1 : 0))
const commands = ['claude', 'claude', 'pandra run ./reviewer']
// How full the context is: a sketch, by the count of what it holds. Empty
// until the story starts, so it fills as the first items arrive.
const full = computed(() => (waiting.value ? 0 : loads[layer.value].length / (loads[0].length + 2)))
// Which of the agent's files each of yours becomes, so a file leaves your
// setup as that one lifts off it.
const taken = (key: string) => agent.findIndex((a) => a.from === key)

// How far each moving item travels: from the middle of the file it comes
// from to its own place, and, for each of your files that stays, from its
// place to the one it closes up to once the others have gone. Measured,
// because both depend on the width.
const offsets = ref<Record<string, [number, number]>>({})
let resize: ResizeObserver | undefined
const measure = () => {
  const root = el.value
  if (!root) return
  const middle = (e: Element) => {
    const r = e.getBoundingClientRect()
    return [r.left + r.width / 2, r.top + r.height / 2]
  }
  const next: Record<string, [number, number]> = {}
  root.querySelectorAll<HTMLElement>('[data-from]').forEach((to) => {
    const from = root.querySelector(`[data-key="${to.dataset.from}"]`)
    if (!from || !to.dataset.id) return
    const [fx, fy] = middle(from)
    const [tx, ty] = middle(to)
    next[to.dataset.id] = [fx - tx, fy - ty]
  })
  // Each of your files keeps its nudge, so the places it closes up between
  // are its slot's without one. The slots never move, so this holds at any
  // step.
  const places = [...root.querySelectorAll<HTMLElement>('.sd-slot')].map((slot, i) => {
    const r = slot.getBoundingClientRect()
    return [r.left - pile[i].x, r.top - pile[i].y]
  })
  pile
    .map((f, i) => ({ f, i }))
    .filter(({ f }) => !f.moves)
    .forEach(({ f, i }, n) => {
      next[`stay-${f.key}`] = [places[n][0] - places[i][0], places[n][1] - places[i][1]]
    })
  offsets.value = next
}
const travel = (id: string) => {
  const [x, y] = offsets.value[id] ?? [0, 0]
  return { '--dx': `${x}px`, '--dy': `${y}px` }
}
const closeUp = (key: string) => {
  const [x, y] = offsets.value[`stay-${key}`] ?? [0, 0]
  return { '--cx': `${x}px`, '--cy': `${y}px` }
}
onMounted(() => {
  measure()
  if (!el.value || !('ResizeObserver' in window)) return
  resize = new ResizeObserver(measure)
  resize.observe(el.value)
})
onBeforeUnmount(() => resize?.disconnect())
</script>

<template>
  <figure
    ref="el"
    class="sd"
    :class="{ 'is-live': live, 'is-waiting': waiting, 'is-picking': picking, 'is-pandra': pandra }"
    :style="{ '--sd-full': full }"
    aria-label="Your Claude Code setup is files spread over ~/.claude and the repository: CLAUDE.md files, a rule file, skills, a command, and MCP servers in .mcp.json, and claude loads them all into every session. What only a review needs moves out of your setup into an agent, reviewer: the review rules as its instructions, the code-review and issue-triage skills, and the jira server. pandra run ./reviewer loads only those, and claude no longer loads them"
  >
    <!-- Your setup: the files lie where they are, a little askew, and those
         that move out leave a gap the rest close up. -->
    <div class="sd-pile" aria-hidden="true">
      <div class="sd-head">
        <span class="sd-logo" v-html="claudeCode" />
        <span class="sd-label"><strong>Your setup</strong><span>~/.claude and the repository</span></span>
      </div>
      <ul class="sd-files">
        <li
          v-for="f in pile"
          :key="f.key"
          class="sd-slot"
          :class="{ 'is-needed': f.needed, 'is-moved': f.moves }"
          :data-key="f.key"
          :style="{ '--x': `${f.x}px`, '--y': `${f.y}px`, '--r': `${f.r}deg`, '--k': taken(f.key), ...closeUp(f.key) }"
        >
          <span class="sd-file"><Icon :svg="kindIcon[f.kind]" />{{ f.path }}</span>
        </li>
      </ul>
    </div>

    <!-- The session beside the agent. -->
    <div class="sd-run" aria-hidden="true">
      <!-- The agent: a slot for each file it takes, filled as the file arrives. -->
      <div class="sd-agent">
        <div class="sd-head">
          <PandraSymbol class="sd-symbol" />
          <span class="sd-label"><strong>reviewer</strong><span>Only what a review needs</span></span>
        </div>
        <ul class="sd-agent-files">
          <li
            v-for="(f, k) in agent"
            :key="f.key"
            class="sd-agent-slot"
            :data-key="f.key"
            :data-id="f.key"
            :data-from="f.from"
            :style="{ ...travel(f.key), '--k': k }"
          >
            <span class="sd-agent-file"><Icon :svg="kindIcon[f.kind]" />{{ f.path }}</span>
          </li>
        </ul>
      </div>

      <!-- The session: the command that starts it, and what it loads. -->
      <div class="sd-ctx">
        <div class="sd-cmds">
          <span v-for="(c, s) in commands" :key="s" :class="{ 'is-current': s === step }"><span class="sd-p">$ </span>{{ c }}</span>
        </div>
        <p class="sd-ctx-title">Loaded into the session’s context</p>
        <!-- Every session's items share one cell, so the most sets the height. -->
        <div class="sd-layers">
          <ul v-for="(items, s) in loads" :key="s" class="sd-layer" :class="{ 'is-current': s === layer }">
            <li
              v-for="(l, k) in items"
              :key="k"
              class="sd-load"
              :class="{ 'is-needed': l.needed }"
              :data-id="`${s}-${k}`"
              :data-from="l.from"
              :style="{ ...travel(`${s}-${k}`), '--k': k }"
            >
              <span class="sd-chip"><Icon :svg="kindIcon[l.kind]" />{{ l.name }}</span>
            </li>
          </ul>
        </div>
        <div class="sd-meter"><span>Context used</span><span class="sd-meter-bar"><span class="sd-meter-fill" /></span></div>
      </div>
    </div>

    <!-- Every caption takes the same cell, so the longest sets the height. -->
    <figcaption class="sd-caption" aria-hidden="true">
      <span v-for="(c, s) in captions" :key="s" :class="{ 'is-current': s === step }">{{ c }}</span>
    </figcaption>
  </figure>
</template>
