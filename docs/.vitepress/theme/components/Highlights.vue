<script setup lang="ts">
import Icon from './Icon.vue'
import { icons } from '../icons'

// Highlights from docs/README.md, in the same order and wording.
// Each card scrolls to its matching section below.
const highlights = [
  {
    id: 'agents-as-code',
    icon: icons.code,
    title: 'Agents as code',
    body: 'Stored in Git, versioned, and tracked.',
  },
  {
    id: 'portable-agents',
    icon: icons.shareNetwork,
    title: 'Portable agents',
    body: 'Share with your team, organization, or anyone in the world.',
  },
  {
    id: 'harness-isolation',
    icon: icons.stack,
    title: 'Harness isolation',
    body: 'Agents are separated from each other and from your personal setup.',
  },
  {
    id: 'vendor-agnostic',
    icon: icons.cpu,
    title: 'Vendor agnostic',
    body: 'Works with your existing harness and model providers.',
  },
  {
    id: 'scriptable-agents',
    icon: icons.terminalWindow,
    title: 'Scriptable agents',
    body: 'Headless mode and lifecycle controls for any automation.',
  },
  {
    id: 'production-ready',
    icon: icons.cube,
    title: 'Production ready',
    body: 'Deploy agents as container images, use GitOps and modern DevOps practices.',
  },
  {
    id: 'security-minded',
    icon: icons.shieldCheck,
    title: 'Security minded',
    body: 'Secrets management, microVM backend, network policies, and trust.',
  },
  {
    id: 'open-by-design',
    icon: icons.globe,
    title: 'Open by design',
    body: 'Open source and builds on open standards.',
  },
]
</script>

<template>
  <section class="band band-highlights" aria-labelledby="home-highlights">
    <div class="band-inner">
      <h2 id="home-highlights" class="home-section-title">Highlights</h2>
      <ul class="hl-grid">
        <li v-for="item in highlights" :key="item.id">
          <a class="hl-card" :href="`#${item.id}`">
            <div class="hl-card-head">
              <Icon class="hl-icon" :svg="item.icon" />
              <h3>{{ item.title }}</h3>
            </div>
            <p>{{ item.body }}</p>
          </a>
        </li>
      </ul>
    </div>
  </section>
</template>
