<script setup lang="ts">
import { computed, ref } from 'vue'
import { useData, withBase } from 'vitepress'

// A quiet line under the page title: when the page changed, and its
// Markdown copy for people and agents (written by vitepress-plugin-llms).
const { page } = useData()
const mdPath = computed(() => withBase('/' + page.value.relativePath.replace(/\/index\.md$/, '.md')))
const updated = computed(() =>
  page.value.lastUpdated
    ? new Date(page.value.lastUpdated).toLocaleDateString('en-US', { year: 'numeric', month: 'short', day: 'numeric' })
    : '',
)
const message = ref('')
let timer: ReturnType<typeof setTimeout> | undefined

async function copyPage() {
  clearTimeout(timer)
  try {
    const res = await fetch(mdPath.value)
    if (!res.ok) throw new Error(String(res.status))
    await navigator.clipboard.writeText(await res.text())
    message.value = 'Copied'
  } catch {
    message.value = 'Copy failed'
  }
  timer = setTimeout(() => (message.value = ''), 2000)
}
</script>

<template>
  <div class="page-actions">
    <span v-if="updated" class="page-actions-item">
      <svg aria-hidden="true" viewBox="0 0 16 16" width="13" height="13"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M8 4.5V8l2.5 1.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/></svg>
      Last updated {{ updated }}
    </span>
    <button type="button" class="page-actions-item" :data-copied="message === 'Copied' || undefined" @click="copyPage">
      <svg aria-hidden="true" viewBox="0 0 16 16" width="13" height="13"><rect x="5" y="5" width="9" height="9" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M11 3.5V3a1 1 0 0 0-1-1H3a1 1 0 0 0-1 1v7a1 1 0 0 0 1 1h.5" fill="none" stroke="currentColor" stroke-width="1.3"/></svg>
      {{ message || 'Copy as Markdown' }}
    </button>
    <a class="page-actions-item" :href="mdPath" target="_blank" rel="noopener">
      <svg aria-hidden="true" viewBox="0 0 16 16" width="13" height="13"><rect x="1.5" y="3.5" width="13" height="9" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M4 10V6l1.5 2L7 6v4M10.5 6v4m-1.5-1.5 1.5 1.5L12 8.5" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/></svg>
      View as Markdown
    </a>
    <span class="visually-hidden" role="status">{{ message }}</span>
  </div>
</template>
