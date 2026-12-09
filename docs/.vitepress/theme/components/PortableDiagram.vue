<script setup lang="ts">
import { ref } from 'vue'
import PandraSymbol from './PandraSymbol.vue'
import { useLoop } from '../loop'

const el = ref<HTMLElement | null>(null)
const { step, live, waiting, select } = useLoop(el, [1800, 2400, 3200])
</script>

<template>
  <figure
    ref="el"
    class="portable"
    :class="{ 'is-live': live, 'is-waiting': waiting, 'is-committing': step === 0, 'is-uploaded': step >= 1, 'is-running': step === 2 }"
    aria-label="GitHub sits above the developer's and user's machines. git add . stages the files, and git commit records the reviewer agent on the developer's machine. git push copies it to GitHub, then pandra run copies it to the user's machine. Each source keeps its copy."
  >
    <div class="portable-stage">
      <div class="portable-sides" aria-hidden="true">
        <div class="portable-side portable-author">
          <span class="portable-label">Developer</span>
        </div>
        <div class="portable-side portable-github">
          <span class="portable-label">GitHub</span>
        </div>
        <div class="portable-side portable-user">
          <span class="portable-label">User</span>
        </div>
      </div>
      <svg class="portable-path" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
        <path d="M25 79 L50 29 L75 79" />
      </svg>
      <div v-for="location in ['author', 'github', 'user']" :key="location" class="portable-file" :class="`portable-file-${location}`" aria-hidden="true">
        <PandraSymbol />
        <span class="portable-file-lines"><i></i><i></i><i></i></span>
        <code>pandra.toml</code>
      </div>
    </div>
    <div class="af-term">
      <button type="button" @mouseenter="select(0, $event)" @focus="select(0, $event)" @click="select(0, $event)" class="af-cmd" :class="{ 'is-current': step === 0 }"><span class="af-p">$ </span>git add . &amp;&amp; git commit -m "reviewer agent"</button>
      <button type="button" @mouseenter="select(1, $event)" @focus="select(1, $event)" @click="select(1, $event)" class="af-cmd" :class="{ 'is-current': step === 1 }"><span class="af-p">$ </span>git push</button>
      <hr class="af-command-divider" aria-hidden="true">
      <button type="button" @mouseenter="select(2, $event)" @focus="select(2, $event)" @click="select(2, $event)" class="af-cmd" :class="{ 'is-current': step === 2 }"><span class="af-p">$ </span>pandra run github.com/<wbr />pandra-io/<wbr />examples/<wbr />reviewer</button>
    </div>
  </figure>
</template>

<style scoped>
.portable {
  position: relative;
  margin: 0;
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--pd-rule);
  border-radius: 12px;
  background: var(--pd-white);
  box-shadow: var(--pd-shadow);
}

.portable-stage { position: relative; padding: 1rem; }

.portable-sides {
  position: relative;
  z-index: 1;
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  grid-template-rows: repeat(2, 10rem);
  gap: 2rem 1rem;
}

.portable-author { grid-area: 2 / 1; }
.portable-user { grid-area: 2 / 2; }
.portable-github { grid-area: 1 / 1 / 2 / 3; justify-self: center; inline-size: calc(50% - 0.5rem); }

.portable-side {
  display: flex;
  flex-direction: column;
  align-items: center;
  padding: 1rem 0.5rem;
  border: 1px dashed var(--pd-rule-strong);
  border-radius: 8px;
  background: var(--pd-canvas);
}

.portable-label { color: var(--pd-muted); font-size: 0.75rem; line-height: 1.25rem; text-align: center; }

.portable-path {
  position: absolute;
  inset: 0;
  inline-size: 100%;
  block-size: 100%;
  fill: none;
  stroke: var(--pd-accent);
  stroke-dasharray: 4 4;
}

.portable-path path { vector-effect: non-scaling-stroke; }

.portable-file {
  position: absolute;
  z-index: 2;
  top: 19rem;
  left: calc(25% + 0.25rem);
  transform: translate(-50%, -50%);
  display: grid;
  justify-items: start;
  gap: 0.5rem;
  inline-size: 6rem;
  padding: 0.625rem;
  border: 1px solid var(--pd-rule-strong);
  border-radius: 6px 18px 6px 6px;
  background: var(--pd-white);
  box-shadow: var(--pd-shadow);
  color: var(--pd-accent);
}

.portable-file .pd-symbol { font-size: 1.25rem; line-height: 1; }
.portable-file code { font-family: var(--vp-font-family-mono); font-size: 0.6875rem; line-height: 1; }
.portable-file-lines { display: grid; gap: 0.3rem; inline-size: 100%; }
.portable-file-lines i { block-size: 3px; border-radius: 2px; background: var(--pd-rule-strong); }
.portable-file-lines i:last-child { inline-size: 60%; }
.is-live.is-committing .portable-file-author { animation: portable-appear 600ms 300ms both; }
.is-live.is-waiting .portable-file-author { animation-play-state: paused; }
@keyframes portable-appear {
  from { opacity: 0; }
  to { opacity: 1; }
}
.portable-file-github,
.portable-file-user { visibility: hidden; }
.portable-file-user { left: 50%; top: 7rem; }
.is-uploaded .portable-file-github { visibility: visible; left: 50%; top: 7rem; }
.is-running .portable-file-user { visibility: visible; left: calc(75% - 0.25rem); top: 19rem; }
.is-live.is-uploaded .portable-file-github,
.is-live.is-running .portable-file-user {
  transition: left 1200ms var(--pd-ease), top 1200ms var(--pd-ease);
}
</style>
