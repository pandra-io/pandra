<script setup lang="ts">
import { ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'

const installCmd = 'curl -fsSL https://pandra.io/install.sh | sh'

const copied = ref(false)
let timer: ReturnType<typeof setTimeout> | undefined

async function copy() {
  clearTimeout(timer)
  try {
    await navigator.clipboard.writeText(installCmd)
    copied.value = true
  } catch {
    copied.value = false
  }
  timer = setTimeout(() => (copied.value = false), 2000)
}
</script>

<template>
  <!-- The page's last call to action: shorter than the Get started block
       under the hero, with a headline of its own, as Bun and Astral end. -->
  <section class="band band-white band-closing" aria-labelledby="heading-closing">
    <div class="band-inner closing">
      <h2 id="heading-closing" class="home-section-title closing-title">Build your first agent in a minute</h2>
      <div class="install-line closing-cmd">
        <code><span class="prompt" aria-hidden="true">$</span> {{ installCmd }}</code>
        <button
          type="button"
          class="install-copy"
          :title="copied ? 'Copied' : 'Copy install command'"
          :aria-label="copied ? 'Copied' : 'Copy install command'"
          :data-copied="copied || undefined"
          @click="copy"
        >
          <Icon :svg="copied ? icons.check : icons.copy" />
        </button>
        <span class="visually-hidden" role="status">{{ copied ? 'Copied' : '' }}</span>
      </div>
      <div class="closing-actions">
        <a class="home-btn home-btn-brand" href="/quickstart">Quickstart <Icon :svg="icons.arrowRight" /></a>
      </div>
    </div>
  </section>
</template>
