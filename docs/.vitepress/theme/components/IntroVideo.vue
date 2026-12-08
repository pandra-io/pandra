<script setup lang="ts">
import { onMounted, ref } from 'vue'
import Icon from './Icon.vue'
import { icons } from '../icons'
import { video } from '../intro-video'

const videoEl = ref<HTMLVideoElement | null>(null)
const ready = ref(false)
const started = ref(false)

onMounted(() => {
  ready.value = true
})

function play() {
  started.value = true
  videoEl.value?.play().catch(() => {})
}
</script>

<template>
  <figure class="hero-video">
    <video
      ref="videoEl"
      class="intro-video"
      :src="video.src"
      :poster="video.poster"
      :controls="!ready || started"
      preload="metadata"
      playsinline
      aria-label="Introduction to Pandra"
      @play="started = true"
    >
      <a :href="video.src">Download the introduction video</a>
    </video>
    <button
      v-if="ready && !started"
      type="button"
      class="intro-video-overlay"
      @click="play"
    >
      <span class="intro-video-play">
        <Icon :svg="icons.playFill" />
        <span>Watch the video</span>
      </span>
    </button>
  </figure>
</template>
