<script setup lang="ts">
import { ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'
import { harnessLogos } from '../harness-logos'
import { useLoop } from '../loop'

const el = ref<HTMLElement | null>(null)
const { step, live, waiting, manual, select } = useLoop(el, [1800, 1900, 1500, 1500, 1800, 1200, 4500])
const claude = harnessLogos.find((h) => h.name === 'Claude Code')?.svg ?? ''
const files = [
  { name: 'skills/review', icon: icons.puzzlePiece },
  { name: 'MCP server', icon: icons.plugs },
  { name: 'instructions.md', icon: icons.fileText },
]
</script>

<template>
  <figure
    ref="el"
    class="production"
    :class="{ 'is-live': live, 'is-manual': manual, 'is-waiting': waiting, 'is-starting': step === 0, 'is-packing': step === 1, 'is-closed': step >= 2 && step <= 4, 'is-published': step === 3, 'is-shipped': step >= 4, 'is-opening': step === 5, 'is-unpacked': step === 6 }"
    aria-label="In Development, docker build creates the acme/reviewer image with the reviewer files and Claude Code. docker push acme/reviewer publishes the image to a registry. In Production, docker pull acme/reviewer downloads the image from the registry. docker run -e ANTHROPIC_API_KEY acme/reviewer passes the API key from the host environment to the container only at runtime."
  >
    <div class="production-stage">
      <div class="production-source" aria-hidden="true">
        <span class="production-heading"><Icon :svg="icons.code" />Development</span>
      </div>
      <div class="production-target" aria-hidden="true">
        <span class="production-heading"><Icon :svg="icons.globe" />Production</span>
      </div>
      <div class="production-shipment" aria-hidden="true">
        <div v-for="(file, i) in files" :key="file.name" class="production-cargo" :style="{ '--i': i, '--rest-y': `${-9 + i * 2.25}rem`, '--tilt': `${(i - 1) * 4}deg` }">
          <span class="production-file"><Icon :svg="file.icon" />{{ file.name }}</span>
        </div>
        <div class="production-cargo" style="--i: 3; --rest-y: -2rem; --tilt: 4deg">
          <span class="production-harness" v-html="claude" />
        </div>
        <div class="production-box">
          <div class="box-face box-back"><span class="box-seal"></span></div>
          <div class="box-face box-left"></div>
          <div class="box-face box-right"></div>
          <div class="box-face box-bottom"><span class="box-seal"></span></div>
          <div class="box-face box-front"><span class="box-seal"></span></div>
          <div class="box-face box-lid"><span class="box-seal"></span></div>
        </div>
      </div>
    </div>
    <div class="af-term">
      <button type="button" @mouseenter="select(2, $event)" @focus="select(2, $event)" @click="select(2, $event)" class="af-cmd" :class="{ 'is-current': step <= 2 }"><span class="af-p">$ </span>docker build -t acme/reviewer .</button>
      <button type="button" @mouseenter="select(3, $event)" @focus="select(3, $event)" @click="select(3, $event)" class="af-cmd" :class="{ 'is-current': step === 3 }"><span class="af-p">$ </span>docker push acme/reviewer</button>
      <hr class="af-command-divider" aria-hidden="true">
      <button type="button" @mouseenter="select(4, $event)" @focus="select(4, $event)" @click="select(4, $event)" class="af-cmd" :class="{ 'is-current': step === 4 }"><span class="af-p">$ </span>docker pull acme/reviewer</button>
      <button type="button" @mouseenter="select(6, $event)" @focus="select(6, $event)" @click="select(6, $event)" class="af-cmd" :class="{ 'is-current': step >= 5 }"><span class="af-p">$ </span>docker run -e ANTHROPIC_API_KEY acme/reviewer</button>
    </div>
  </figure>
</template>

<style scoped>
.production {
  position: relative;
  margin: 0;
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--pd-rule);
  border-radius: 12px;
  background: var(--pd-white);
  box-shadow: var(--pd-shadow);
}
.production-stage { position: relative; block-size: 24rem; }
.production-heading { display: flex; align-items: center; justify-content: center; gap: 0.375rem; font-size: 0.75rem; color: var(--pd-muted); }
.production-heading .pd-icon { font-size: 1.25rem; }
.production-source, .production-target { position: absolute; inset-block: 1rem; inline-size: calc(50% - 1rem); padding-block-start: 0.875rem; border: 1px dashed var(--pd-rule-strong); border-radius: 8px; background: var(--pd-canvas); }
.production-source { left: 0.75rem; }
.production-target { right: 0.75rem; }
.production-shipment { position: absolute; top: 15rem; left: 25%; inline-size: 6rem; block-size: 5rem; transform: translateX(-50%); perspective: 700px; }
.production-box { position: absolute; inset: 0; transform-style: preserve-3d; transform: rotateX(-20deg) rotateY(-28deg); }
.box-face { position: absolute; inline-size: 6rem; block-size: 5rem; border: 1px solid #967348; background: #d6b385; }
.box-front { transform: translateZ(3rem); }
.box-back { transform: translateZ(-3rem); background: #a88354; }
.box-right { transform: rotateY(90deg) translateZ(3rem); background: #bd9765; }
.box-left { transform: rotateY(-90deg) translateZ(3rem); background: #c9a373; }
.box-bottom { top: 5rem; block-size: 6rem; transform-origin: center top; transform: translateZ(-3rem) rotateX(90deg); background: #9d784b; }
.box-lid { block-size: 6rem; transform-origin: center top; transform: translateZ(-3rem) rotateX(160deg); background: #e3c498; }
.box-seal { position: absolute; top: 0; left: calc(50% - 0.5rem); inline-size: 1rem; block-size: 100%; background: #507b60; opacity: 0; }
.production-cargo { position: absolute; z-index: 2; top: 0; left: 50%; transform: translate(-50%, var(--rest-y)) rotate(var(--tilt)); }
.production-file { display: flex; align-items: center; gap: 0.375rem; padding: 0.375rem 0.5rem; border: 1px solid var(--pd-rule-strong); border-radius: 5px; background: var(--pd-white); box-shadow: var(--pd-shadow); font-family: var(--vp-font-family-mono); font-size: 0.625rem; white-space: nowrap; }
.production-file .pd-icon { color: var(--pd-accent); font-size: 0.875rem; }
.production-harness { display: flex; padding: 0.5rem; border: 1px solid var(--pd-rule-strong); border-radius: 8px; background: var(--pd-white); }
.production-harness :deep(svg) { inline-size: 1.75rem; block-size: 1.75rem; }
.is-closed .production-cargo, .is-opening .production-cargo, .is-shipped:not(.is-unpacked) .production-cargo { opacity: 0; }
.is-closed .box-lid { transform: translateZ(-3rem) rotateX(90deg); }
.is-closed .box-seal { opacity: 1; }
.is-published .production-shipment { left: 50%; }
.is-shipped .production-shipment { left: calc(75% - 0.125rem); }
.is-live.is-packing .production-cargo { animation: cargo-pack 900ms calc(var(--i) * 220ms) both; }
.is-live.is-closed .box-lid { transition: transform 600ms var(--pd-ease); }
.is-live.is-closed .box-seal { transition: opacity 250ms 650ms; }
.is-live.is-published .production-shipment, .is-live.is-shipped .production-shipment { transition: left 1400ms var(--pd-ease); }
.is-live.is-opening .box-seal { transition: opacity 200ms; }
.is-live.is-opening .box-lid { transition: transform 650ms 250ms var(--pd-ease); }
.is-live.is-starting .production-shipment { animation: shipment-fade 500ms reverse both; }
.is-live.is-unpacked:not(.is-manual) .production-shipment { animation: shipment-fade 700ms 3600ms both; }
.is-live.is-unpacked .production-cargo { animation: cargo-unpack 950ms calc(var(--i) * 120ms) both; }
@keyframes shipment-fade {
  from { opacity: 1; }
  to { opacity: 0; }
}
@keyframes cargo-pack {
  0% { transform: translate(-50%, var(--rest-y)) rotate(var(--tilt)); opacity: 1; }
  35% { transform: translate(-50%, calc(var(--rest-y) - 1.5rem)) rotate(-8deg); opacity: 1; }
  85%, 100% { transform: translate(-50%, 1rem) scale(0.35); opacity: 0; }
}
@keyframes cargo-unpack {
  0% { transform: translate(-50%, 1rem) scale(0.35); opacity: 0; }
  25% { opacity: 1; }
  75% { transform: translate(-50%, calc(var(--rest-y) - 1rem)) rotate(var(--tilt)); }
  100% { transform: translate(-50%, var(--rest-y)) rotate(var(--tilt)); opacity: 1; }
}
</style>
