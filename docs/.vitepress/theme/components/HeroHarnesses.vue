<script setup lang="ts">
import { harnessLogos } from '../harness-logos'
</script>

<template>
  <section class="band hl-harnesses-strip" aria-label="Supported harnesses">
    <div class="band-inner hl-harnesses">
      <span class="hl-harnesses-label">Works with</span>
      <div class="hl-harnesses-list">
        <span v-for="h in harnessLogos" :key="h.name" class="hl-harness-pill">
          <span class="hl-harness-logo" aria-hidden="true" v-html="h.svg" />{{ h.name }}
        </span>
      </div>
    </div>
  </section>
</template>
