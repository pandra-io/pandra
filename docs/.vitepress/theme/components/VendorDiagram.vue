<script setup lang="ts">
import { ref } from 'vue'
import PandraSymbol from './PandraSymbol.vue'
import { harnessLogos } from '../harness-logos'
import { useLoop } from '../loop'

const harnesses = [
  { name: 'Claude Code', flag: 'claude-code', config: 'settings.json', accent: '#c76f50' },
  { name: 'Codex', flag: 'codex', config: 'config.toml', accent: '#5c8fca' },
  { name: 'Pi', flag: 'pi', config: 'settings.json', accent: '#c69a38' },
].map((h) => ({ ...h, svg: harnessLogos.find((logo) => logo.name === h.name)?.svg ?? '' }))
const el = ref<HTMLElement | null>(null)
const { step, live, waiting, select } = useLoop(el, [4000, 4000, 4000])
</script>

<template>
  <figure ref="el" class="harness-diagram" :class="{ 'is-live': live, 'is-waiting': waiting }" aria-label="The reviewer agent visits Claude Code, Codex, and Pi. Its pandra.toml slides into each harness and becomes that harness's configuration: settings.json for Claude Code and Pi, and config.toml for Codex.">
    <div class="harness-stage" aria-hidden="true">
      <div class="harness-agent">
        <div class="harness-identity">
          <PandraSymbol />
          <strong>reviewer</strong>
        </div>
        <div class="harness-config harness-source">
          <code>pandra.toml</code>
          <span></span><span></span><span></span>
        </div>
      </div>
      <div class="harness-options">
        <div v-for="(h, i) in harnesses" :key="h.flag" class="harness-option" :class="{ 'is-current': step === i }">
          <div class="harness-identity">
            <span class="harness-logo" v-html="h.svg" />
            <strong>{{ h.name }}</strong>
          </div>
          <div class="harness-config harness-result" :style="{ '--config-accent': h.accent }">
            <div class="harness-filename"><code class="source-name">pandra.toml</code><code class="result-name">{{ h.config }}</code></div>
            <span></span><span></span><span></span>
          </div>
        </div>
      </div>
    </div>
    <div class="af-term">
      <button type="button" @mouseenter="select(i, $event)" @focus="select(i, $event)" @click="select(i, $event)" v-for="(h, i) in harnesses" :key="h.flag" class="af-cmd" :class="{ 'is-current': step === i }"><span class="af-p">$ </span>pandra run ./reviewer --harness {{ h.flag }}</button>
    </div>
  </figure>
</template>

<style scoped>
.harness-diagram {
  margin: 0;
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--pd-rule);
  border-radius: 12px;
  background: var(--pd-white);
  box-shadow: var(--pd-shadow);
}

.harness-stage { --harness-row: 10.5rem; --harness-width: min(45cqw, 13rem); container-type: inline-size; position: relative; padding: 1rem; }

.harness-agent {
  position: absolute;
  top: 1rem;
  left: calc(1rem + 25cqw - 3rem);
  display: grid;
  justify-items: center;
  align-content: start;
  gap: 0.375rem;
  inline-size: 6rem;
  block-size: var(--harness-row);
  padding-block-start: 0.75rem;
}

.harness-agent .pd-symbol { font-size: 2rem; line-height: 1; }
.harness-agent strong { font-size: 0.75rem; line-height: 1.25rem; font-weight: 560; }

.harness-options { display: grid; justify-items: center; margin-inline-start: 50%; }
.harness-option {
  grid-area: 1 / 1;
  visibility: hidden;
  position: relative;
  display: grid;
  justify-items: center;
  align-content: start;
  inline-size: var(--harness-width);
  block-size: var(--harness-row);
  padding: 0.75rem;
  border: 1px solid var(--pd-rule);
  border-radius: 8px;
  background: var(--pd-canvas);
  text-align: center;
}
.harness-identity { display: grid; justify-items: center; gap: 0.375rem; }
.harness-option.is-current { visibility: visible; border-color: var(--pd-accent); background: var(--pd-accent-soft); }
.harness-logo { display: flex; font-size: 2rem; }
.harness-logo :deep(svg) { inline-size: 1em; block-size: 1em; }
.harness-option strong { font-size: 0.75rem; line-height: 1.25rem; font-weight: 560; }
.harness-config {
  position: absolute;
  top: 5rem;
  left: calc(50% - 3rem);
  display: grid;
  gap: 0.375rem;
  inline-size: 6rem;
  padding: 0.75rem 0.375rem;
  border: 1px solid var(--pd-rule-strong);
  border-radius: 4px 12px 4px 4px;
  background: var(--pd-white);
  text-align: start;
}
.harness-config code { display: block; font-family: var(--vp-font-family-mono); font-size: 0.625rem; line-height: 1rem; overflow-wrap: anywhere; }
.harness-config span { block-size: 3px; border-radius: 2px; background: currentColor; opacity: 0.3; }
.harness-config span:last-child { inline-size: 60%; }
.harness-source { color: var(--pd-muted); }
.harness-result { visibility: hidden; color: var(--config-accent); border-color: var(--config-accent); background: color-mix(in srgb, var(--config-accent) 12%, var(--pd-white)); }
.harness-config code { color: var(--pd-ink); }
.harness-filename { display: grid; }
.harness-filename code { grid-area: 1 / 1; }
.source-name { opacity: 0; }
.harness-option.is-current .harness-result { visibility: visible; }
.is-live .harness-option.is-current .harness-result { animation: harness-adapt 1800ms 600ms both; }
.is-live .harness-option.is-current .source-name { animation: harness-source-name 1800ms 600ms both; }
.is-live .harness-option.is-current .result-name { animation: harness-result-name 1800ms 600ms both; }
@keyframes harness-adapt {
  0% { opacity: 0; }
  15%, 100% { opacity: 1; }
  0%, 15% { transform: translateX(-50cqw); }
  0%, 65% { color: var(--pd-muted); border-color: var(--pd-rule-strong); background: var(--pd-white); }
  65%, 100% { transform: translateX(0); }
}
@keyframes harness-source-name { 0%, 65% { opacity: 1; } 85%, 100% { opacity: 0; } }
@keyframes harness-result-name { 0%, 65% { opacity: 0; } 85%, 100% { opacity: 1; } }
</style>
