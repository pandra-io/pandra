<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'
import { arrowHead, arrowPath, isMono, text, type Item, type Layout } from '../drawing'

// A guide page's diagram, drawn whole: `wide` in the content column and
// `narrow` on a phone, chosen by the width the diagram has. The page's
// numbered list under it describes it (config.mts), so the drawing itself is
// hidden from screen readers.
//
// A sequence (`sequence`), lanes with time flowing down, draws its numbered items in order once it scrolls
// into view, and the reader can replay it. Before the page's script runs, and
// for a reader who asks for reduced motion, it is drawn complete; the layout
// never changes.
const props = defineProps<{ wide: Layout; narrow: Layout; sequence?: boolean }>()

const el = ref<HTMLElement | null>(null)
const state = ref<'still' | 'armed' | 'playing'>('still')
const round = ref(0)
let observer: IntersectionObserver | undefined

onMounted(() => {
  if (!props.sequence || !el.value || !('IntersectionObserver' in window)) return
  if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
  state.value = 'armed'
  observer = new IntersectionObserver(
    (entries) => {
      if (!entries.some((e) => e.isIntersecting)) return
      state.value = 'playing'
      observer?.disconnect()
    },
    { threshold: 0.35 },
  )
  observer.observe(el.value)
})
onBeforeUnmount(() => observer?.disconnect())

const replay = () => {
  state.value = 'playing'
  round.value++
}

const parts = (layout: Layout) => layout.items
const lines = (i: Item & { k: 'arrow' }) => (i.label === undefined ? [] : Array.isArray(i.label) ? i.label : [i.label])
</script>

<template>
  <div ref="el" class="fg" :class="[`is-${state}`, { 'fg-seq': sequence }]">
    <div :key="round" class="fg-board" aria-hidden="true">
      <svg
        v-for="(layout, n) in [wide, narrow]"
        :key="n"
        :class="n === 0 ? 'fg-wide' : 'fg-narrow'"
        :viewBox="`0 0 ${layout.w} ${layout.h}`"
        xmlns="http://www.w3.org/2000/svg"
      >
        <g v-for="(i, j) in parts(layout)" :key="j" :class="{ 'fg-step': i.k !== 'lane' && i.step !== undefined }" :style="i.k !== 'lane' && i.step !== undefined ? { '--s': i.step } : undefined">
          <template v-if="i.k === 'group'">
            <rect class="fg-group" :class="{ 'is-key': i.key }" :x="i.x" :y="i.y" :width="i.w" :height="i.h" rx="12" />
            <text class="fg-group-label" :class="{ 'is-key': i.key }" :x="i.x + 12" :y="i.y + 19">{{ i.label }}</text>
          </template>

          <template v-else-if="i.k === 'box'">
            <rect class="fg-box" :class="{ 'is-key': i.key }" :x="i.x" :y="i.y" :width="i.w" :height="i.h" rx="8" />
            <text
              v-if="i.title"
              class="fg-title"
              :class="{ 'fg-mono': isMono(i.title) }"
              :x="i.center ? i.x + i.w / 2 : i.x + 12"
              :y="i.lines?.length || i.h > 60 ? i.y + 22 : i.y + i.h / 2 + 5"
              :text-anchor="i.center ? 'middle' : 'start'"
            >{{ text(i.title) }}</text>
            <text
              v-for="(l, m) in i.lines ?? []"
              :key="m"
              class="fg-sub"
              :class="{ 'fg-mono': isMono(l) }"
              :x="i.center ? i.x + i.w / 2 : i.x + 12"
              :y="i.y + (i.title ? 41 : 21) + m * 17"
              :text-anchor="i.center ? 'middle' : 'start'"
            >{{ text(l) }}</text>
          </template>

          <template v-else-if="i.k === 'arrow'">
            <path class="fg-line" :class="{ 'is-back': i.back }" :d="arrowPath(i.join ? i.pts : [...i.pts.slice(0, -1), arrowHead(i.pts).end])" />
            <path v-if="!i.join" class="fg-head" :d="arrowHead(i.pts).head" />
            <text
              v-for="(l, m) in lines(i)"
              :key="m"
              class="fg-label"
              :class="{ 'fg-mono': isMono(l), 'is-back': i.back }"
              :x="i.lx"
              :y="(i.ly ?? 0) + m * 16"
              :text-anchor="i.anchor ?? 'start'"
            >{{ text(l) }}</text>
            <g v-if="i.badge" class="fg-badge">
              <circle :cx="i.bx" :cy="i.by" r="9.5" />
              <text :x="i.bx" :y="(i.by ?? 0) + 4" text-anchor="middle">{{ i.badge }}</text>
            </g>
          </template>

          <template v-else-if="i.k === 'lane'">
            <line class="fg-lane" :x1="i.x" :x2="i.x" :y1="i.y1" :y2="i.y2" />
            <text
              v-for="(t, m) in [i.title].flat()"
              :key="m"
              class="fg-lane-title"
              :x="i.x"
              :y="i.y1 - 10 - ([i.title].flat().length - 1 - m) * 16"
              text-anchor="middle"
            >{{ t }}</text>
          </template>

          <g v-else-if="i.k === 'badge'" class="fg-badge">
            <circle :cx="i.x" :cy="i.y" r="9.5" />
            <text :x="i.x" :y="i.y + 4" text-anchor="middle">{{ i.n }}</text>
          </g>

          <text
            v-else-if="i.k === 'text'"
            class="fg-text"
            :class="{ 'fg-mono': isMono(i.text), 'is-muted': i.muted }"
            :x="i.x"
            :y="i.y"
            :text-anchor="i.anchor ?? 'start'"
          >{{ text(i.text) }}</text>
        </g>
      </svg>
    </div>
    <button v-if="state !== 'still'" type="button" class="fg-replay" @click="replay">
      <Icon :svg="icons.arrowCounterClockwise" />Replay
    </button>
  </div>
</template>
