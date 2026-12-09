<script setup lang="ts">
import { computed, ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'
import PandraSymbol from './PandraSymbol.vue'
import { harnessLogos } from '../harness-logos'
import { useLoop } from '../loop'

const el = ref<HTMLElement | null>(null)
const { step, live, waiting, manual, select } = useLoop(el, [1600, 3600, 3600, 3000])
const running = computed(() => step.value === 1 || step.value === 2 || (!live.value && !manual.value))
const claude = harnessLogos.find((h) => h.name === 'Claude Code')?.svg ?? ''
const personal = [
  { name: 'skills/commit', icon: icons.puzzlePiece, x: 20, y: 1.5, tilt: -7 },
  { name: 'MCP · GitHub', icon: icons.plugs, x: 74, y: 2, tilt: 5 },
  { name: 'memories/work.md', icon: icons.fileText, x: 43, y: 4.5, tilt: -4 },
  { name: 'skills/deploy', icon: icons.puzzlePiece, x: 79, y: 6.5, tilt: 8 },
  { name: 'MCP · Slack', icon: icons.plugs, x: 21, y: 7.5, tilt: -5 },
  { name: 'memories/style.md', icon: icons.fileText, x: 60, y: 9.5, tilt: 4 },
  { name: 'skills/triage', icon: icons.puzzlePiece, x: 22, y: 12, tilt: -8 },
  { name: 'MCP · Linear', icon: icons.plugs, x: 77, y: 12.5, tilt: 6 },
  { name: 'CLAUDE.md', icon: icons.fileText, x: 44, y: 13.75, tilt: -3 },
]
const agents = [
  { name: 'reviewer', skill: 'skills/review', server: 'Context7' },
  { name: 'triage', skill: 'skills/triage', server: 'GitHub' },
]
</script>

<template>
  <figure ref="el" class="isolation" :class="{ 'is-live': live, 'is-waiting': waiting, 'is-running': running }" aria-label="The ~/.claude panel holds your personal instructions, memories, skills, and MCP servers. At first, the personal cards are scattered across the full panel. pandra run reviewer creates the reviewer area beside the panel. The panel narrows and its cards gather into a stack. pandra run triage adds the triage area beside the panel. pandra session prune removes both agent areas, expands the panel, and scatters the personal cards again.">
    <div class="isolation-stage" aria-hidden="true">
      <div class="isolation-personal">
        <div class="isolation-heading"><span class="isolation-logo" v-html="claude" />~/.claude</div>
        <div class="isolation-personal-files">
          <span v-for="(file, i) in personal" :key="file.name" class="isolation-file" :style="{ '--x': `${file.x}%`, '--y': `${file.y}rem`, '--tilt': `${file.tilt}deg`, '--stack-y': `${1.125 + i * 1.5}rem` }"><Icon :svg="file.icon" />{{ file.name }}</span>
        </div>
      </div>
      <div v-for="(agent, i) in agents" :key="agent.name" class="isolation-agent" :class="{ 'is-present': running && step > i }" :style="{ '--agent-i': i }">
        <span class="isolation-label"><PandraSymbol />{{ agent.name }}</span>
        <div class="isolation-files">
          <span class="isolation-file"><Icon :svg="icons.puzzlePiece" />{{ agent.skill }}</span>
          <span class="isolation-file"><Icon :svg="icons.plugs" />{{ agent.server }}</span>
          <span class="isolation-file"><Icon :svg="icons.fileText" />instructions.md</span>
        </div>
      </div>
    </div>
    <div class="af-term">
      <button type="button" @mouseenter="select(0, $event)" @focus="select(0, $event)" @click="select(0, $event)" class="af-cmd" :class="{ 'is-current': (live || manual) && step === 0 }"># Your coding agent setup is untouched</button>
      <button type="button" @mouseenter="select(1, $event)" @focus="select(1, $event)" @click="select(1, $event)" class="af-cmd" :class="{ 'is-current': (live || manual) && step === 1 }"><span class="af-p">$ </span>pandra run reviewer</button>
      <button type="button" @mouseenter="select(2, $event)" @focus="select(2, $event)" @click="select(2, $event)" class="af-cmd" :class="{ 'is-current': (live || manual) && step === 2 }"><span class="af-p">$ </span>pandra run triage</button>
      <button type="button" @mouseenter="select(3, $event)" @focus="select(3, $event)" @click="select(3, $event)" class="af-cmd" :class="{ 'is-current': (live || manual) && step === 3 }"><span class="af-p">$ </span>pandra session prune</button>
    </div>
  </figure>
</template>

<style scoped>
.isolation { margin: 0; overflow: hidden; border: 1px solid var(--pd-rule); border-radius: 12px; background: var(--pd-white); box-shadow: var(--pd-shadow); }
.isolation-heading { display: flex; align-items: center; justify-content: center; gap: 0.375rem; padding: 0.375rem 0.25rem; border-bottom: 1px solid var(--pd-rule); font-size: 0.75rem; font-weight: 600; }
.isolation-logo { display: flex; }
.isolation-logo :deep(svg), .isolation-label > svg { inline-size: 1.25rem; block-size: 1.25rem; }
.isolation-stage { position: relative; container-type: inline-size; block-size: 17rem; margin: 1rem; }
.isolation-personal, .isolation-agent { position: absolute; inset-block: 0; border-radius: 8px; }
.isolation-personal { z-index: 1; left: 0; inline-size: 100%; overflow: hidden; border: 1px solid var(--pd-rule-strong); background: var(--pd-canvas); }
.isolation-personal-files { position: relative; color: var(--pd-muted); }
.isolation-personal .isolation-file { --edge: clamp(3.25rem, 13cqw, 4.25rem); position: absolute; left: clamp(var(--edge), var(--x), 100% - var(--edge)); top: var(--y); padding: 0.125rem 0.25rem; line-height: 1rem; transform: translate(-50%, -50%) rotate(var(--tilt)); }
.is-running .isolation-personal { inline-size: 47%; }
.is-running .isolation-personal .isolation-file { left: 50%; top: var(--stack-y); }
/* A live diagram starts idle after the static preview. */
.is-live:not(.is-waiting) .isolation-personal { transition: inline-size 800ms var(--pd-ease); }
.is-live:not(.is-waiting) .isolation-personal .isolation-file { transition: left 800ms var(--pd-ease), top 800ms var(--pd-ease), transform 800ms var(--pd-ease); }
.isolation-label { display: flex; align-items: center; justify-content: center; gap: 0.375rem; block-size: 1.5rem; margin-bottom: 0.5rem; font-size: 0.75rem; font-weight: 600; }
.isolation-files { display: grid; justify-items: center; gap: 0.375rem; }
.isolation-file { display: flex; align-items: center; gap: 0.375rem; padding: 0.5rem; border: 1px solid var(--pd-rule-strong); border-radius: 5px; background: var(--pd-white); font-family: var(--vp-font-family-mono); font-size: clamp(0.5rem, 2.25cqw, 0.6875rem); white-space: nowrap; }
.isolation-agent { inset-block: auto; top: calc(var(--agent-i) * 8.75rem); block-size: 8.25rem; right: 0; inline-size: 49%; border: 1px dashed var(--pd-accent); background: var(--pd-canvas); opacity: 0; transform: scaleX(0.85); transform-origin: right; }
.isolation-agent { padding: 0.5rem; }
.isolation-agent .isolation-label { block-size: 1.25rem; margin-bottom: 0.375rem; }
.isolation-agent .isolation-files { gap: 0.25rem; opacity: 0; transform: translateY(0.5rem); }
.isolation-agent .isolation-file { max-inline-size: 100%; padding: 0.25rem 0.375rem; line-height: 1rem; }
.isolation-agent .pd-icon { color: var(--pd-accent); }
.isolation-agent.is-present { opacity: 1; transform: none; }
.isolation-agent.is-present .isolation-files { opacity: 1; transform: none; }
.is-live:not(.is-waiting) .isolation-agent { transition: opacity 400ms, transform 700ms var(--pd-ease); }
.is-live:not(.is-waiting) .isolation-agent .isolation-files { transition: opacity 400ms, transform 400ms var(--pd-ease); }
</style>
