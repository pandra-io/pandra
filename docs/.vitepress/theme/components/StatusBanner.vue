<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'

// VitePress positions its fixed navigation below --vp-layout-top-height, so the
// banner reports its own height, which changes as its text wraps.
const el = ref<HTMLElement>()
let observer: ResizeObserver | undefined
onMounted(() => {
  observer = new ResizeObserver(([entry]) => {
    const height = entry.borderBoxSize?.[0]?.blockSize ?? el.value!.offsetHeight
    document.documentElement.style.setProperty('--vp-layout-top-height', `${height}px`)
  })
  observer.observe(el.value!)
})
onBeforeUnmount(() => observer?.disconnect())
</script>

<template>
  <aside ref="el" class="status-banner" aria-label="Project status">
    <p>
      Pandra <code>0.1.0-rc.2</code> is a preview of the first release, <code>0.1.0</code>. Commands and file formats can still change before <code>0.1.0</code>.
      <a href="/overview">What works today</a>
    </p>
  </aside>
</template>
