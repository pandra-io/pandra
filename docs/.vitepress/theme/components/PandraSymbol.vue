<script setup lang="ts">
import { useId } from 'vue'
import { symbolDark, symbolLight } from '../brand'

// Each symbol on the page names its gradient for itself, so no two share an id.
const id = useId()
const own = (svg: string) => svg.replace(/pandra-symbol-(light|dark)-ink/g, (name) => `${name}-${id}`)
const svg = own(symbolLight) + own(symbolDark)
</script>

<template>
  <span class="pd-symbol" aria-hidden="true" v-html="svg" />
</template>
