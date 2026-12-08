<script setup lang="ts">
// Draws the ```mermaid blocks of the page that is showing, in the colors of
// the current theme. The block's source stays in `data-source`, so a change of
// theme or page draws it again; mermaid itself loads only on a page that has one.
import { onMounted, onBeforeUnmount, watch } from 'vue'
import { useRoute } from 'vitepress'

const route = useRoute()
let count = 0
let observer: MutationObserver | undefined

async function draw() {
  const blocks = [...document.querySelectorAll<HTMLElement>('pre.mermaid')]
  if (!blocks.length) return
  const { default: mermaid } = await import('mermaid')
  // Boxes are sized from the text's measured width, so measure with fonts that have loaded.
  await document.fonts?.ready
  const dark = document.documentElement.classList.contains('dark')
  mermaid.initialize({
    startOnLoad: false,
    // The neo look in the monochrome redux themes, with mermaid's default ELK layout.
    look: 'neo',
    theme: dark ? 'redux-dark' : 'redux',
    fontFamily: 'system-ui, -apple-system, "Segoe UI", Roboto, sans-serif',
    securityLevel: 'strict',
    htmlLabels: true,
    flowchart: { useMaxWidth: true, padding: 12 },
  })
  for (const block of blocks) {
    const source = (block.dataset.source ??= block.textContent ?? '')
    try {
      const { svg } = await mermaid.render(`mermaid-${count++}`, source)
      block.innerHTML = svg
      block.dataset.drawn = 'true'
    } catch {
      // A diagram that does not parse stays as its source.
      block.textContent = source
    }
  }
}

onMounted(() => {
  draw()
  observer = new MutationObserver(draw)
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] })
})
onBeforeUnmount(() => observer?.disconnect())
watch(() => route.path, () => setTimeout(draw, 0), { flush: 'post' })
</script>

<template><span hidden /></template>
