<script setup lang="ts">
// An icon in the text's color, sized by the font size around it.
defineProps<{ svg: string }>()
</script>

<template>
  <span class="pd-icon" aria-hidden="true" v-html="svg" />
</template>
