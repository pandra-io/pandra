<script setup lang="ts">
import { ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'

defineProps<{
  sectionId?: string
}>()

const installCmd = 'curl -fsSL https://pandra.io/install.sh | sh'
const exampleCmd = 'pandra run github.com/pandra-io/pandra/examples/hello-world'

const copied = ref<'install' | 'example' | ''>('')
let timer: ReturnType<typeof setTimeout> | undefined

async function copy(which: 'install' | 'example', text: string) {
  clearTimeout(timer)
  try {
    await navigator.clipboard.writeText(text)
    copied.value = which
  } catch {
    copied.value = ''
  }
  timer = setTimeout(() => (copied.value = ''), 2000)
}
</script>

<template>
  <section :id="sectionId" class="band band-white band-gs" aria-label="Get started">
    <div class="band-inner">
      <div class="gs-grid">
        <div class="gs-card gs-tour">
          <div class="gs-card-top">
            <h2><Icon class="gs-tour-icon" :svg="icons.compass" />Explore Pandra</h2>
            <p>
              Let us walk you through Pandra, step by step. See what it's like using Pandra, and what it is capable of.
            </p>
          </div>
          <div class="gs-tour-foot">
            <a class="home-btn home-btn-brand" href="/quickstart">
              Quickstart <Icon :svg="icons.arrowRight" />
            </a>
          </div>
        </div>

        <div class="gs-stack">
          <div class="gs-card gs-step">
            <div class="gs-step-head">
              <h2><Icon class="gs-icon" :svg="icons.downloadSimple" />Install</h2>
              <a class="gs-link" href="/installation">All install options <Icon :svg="icons.arrowRight" /></a>
            </div>
            <div class="install-line gs-cmd">
              <code><span class="prompt" aria-hidden="true">$</span> {{ installCmd }}</code>
              <button
                type="button"
                class="install-copy"
                :title="copied === 'install' ? 'Copied' : 'Copy install command'"
                :aria-label="copied === 'install' ? 'Copied' : 'Copy install command'"
                :data-copied="copied === 'install' || undefined"
                @click="copy('install', installCmd)"
              >
                <Icon :svg="copied === 'install' ? icons.check : icons.copy" />
              </button>
              <span class="visually-hidden" role="status">{{ copied === 'install' ? 'Copied' : '' }}</span>
            </div>
          </div>

          <div class="gs-card gs-step">
            <div class="gs-step-head">
              <h2><Icon class="gs-icon" :svg="icons.play" />Try an example</h2>
              <a class="gs-link" href="/examples/">Browse examples <Icon :svg="icons.arrowRight" /></a>
            </div>
            <div class="install-line gs-cmd">
              <code><span class="prompt" aria-hidden="true">$</span> {{ exampleCmd }}</code>
              <button
                type="button"
                class="install-copy"
                :title="copied === 'example' ? 'Copied' : 'Copy example command'"
                :aria-label="copied === 'example' ? 'Copied' : 'Copy example command'"
                :data-copied="copied === 'example' || undefined"
                @click="copy('example', exampleCmd)"
              >
                <Icon :svg="copied === 'example' ? icons.check : icons.copy" />
              </button>
              <span class="visually-hidden" role="status">{{ copied === 'example' ? 'Copied' : '' }}</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
