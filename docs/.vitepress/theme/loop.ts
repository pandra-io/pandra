import { onBeforeUnmount, onMounted, ref, type Ref } from 'vue'

// A diagram steps through a short story and starts over, so a visitor who
// scrolled past the first time still sees it. It moves only while it is on
// screen and the tab is visible. Before the page's script runs, without it,
// and for visitors who ask for reduced motion, it rests on the last step,
// which shows the whole story at once.
export function useLoop(el: Ref<HTMLElement | null>, durations: number[]) {
  const last = durations.length - 1
  const step = ref(last)
  // Whether the story plays: a diagram can lay out room it needs only then.
  const live = ref(false)
  const manual = ref(false)
  let resumeOnLeave = false
  let pressTarget: EventTarget | null = null
  // Whether the story waits on its first step for the visitor to reach it,
  // so it starts from the beginning where they can see it, not while they
  // read the page above. A diagram holds its first step's entrances at
  // their start meanwhile.
  const waiting = ref(false)
  let timer: number | undefined
  let settle: number | undefined
  // How much of the diagram is in view: some of it, or nearly all that fits.
  let onScreen = false
  let whole = false
  let observer: IntersectionObserver | undefined

  const stop = () => {
    window.clearTimeout(timer)
    timer = undefined
  }
  const rememberPress = (event: PointerEvent) => {
    pressTarget = event.target
  }
  const clearPress = () => {
    pressTarget = null
  }
  const select = (index: number, event: FocusEvent | MouseEvent) => {
    // A press can focus the button even if a drag prevents the click.
    const pointerFocus = event.type === 'focus' && pressTarget instanceof Node
      && event.target instanceof Node && event.target.contains(pressTarget)
    resumeOnLeave = pointerFocus || event.type === 'mouseenter' || (event instanceof MouseEvent && event.detail > 0)
    manual.value = true
    waiting.value = false
    stop()
    window.clearTimeout(settle)
    settle = undefined
    step.value = index
  }
  const tick = () => {
    timer = window.setTimeout(() => {
      step.value = step.value === last ? 0 : step.value + 1
      tick()
    }, durations[step.value])
  }
  const sync = () => {
    const looking = onScreen && !document.hidden
    // With only part of it in view, the story starts once the visitor stays.
    if (waiting.value && looking && !whole) {
      if (settle === undefined) {
        settle = window.setTimeout(() => {
          waiting.value = false
          sync()
        }, 1000)
      }
      return
    }
    window.clearTimeout(settle)
    settle = undefined
    if (looking) waiting.value = false
    if (looking && live.value && !manual.value) {
      if (timer === undefined) tick()
    } else stop()
  }

  const resume = () => {
    clearPress()
    if (!live.value || !resumeOnLeave) return
    resumeOnLeave = false
    manual.value = false
    sync()
  }

  onMounted(() => {
    if (!el.value || !('IntersectionObserver' in window)) return
    if (!window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      step.value = 0
      live.value = true
      waiting.value = true
    }
    observer = new IntersectionObserver(
      (entries) => {
        const e = entries[entries.length - 1]
        // What can be in view: all of a diagram shorter than the window, or
        // the window's height of a taller one.
        const room = Math.min(e.boundingClientRect.height, e.rootBounds?.height ?? window.innerHeight)
        const seen = e.isIntersecting && room > 0 ? e.intersectionRect.height / room : 0
        onScreen = seen >= 0.3
        whole = seen >= 0.9
        sync()
      },
      { threshold: Array.from({ length: 21 }, (_, i) => i / 20) },
    )
    observer.observe(el.value)
    el.value.addEventListener('pointerdown', rememberPress, true)
    el.value.addEventListener('mouseleave', resume)
    window.addEventListener('pointerup', clearPress, true)
    window.addEventListener('pointercancel', clearPress, true)
    document.addEventListener('visibilitychange', sync)
  })

  onBeforeUnmount(() => {
    stop()
    window.clearTimeout(settle)
    observer?.disconnect()
    el.value?.removeEventListener('pointerdown', rememberPress, true)
    el.value?.removeEventListener('mouseleave', resume)
    window.removeEventListener('pointerup', clearPress, true)
    window.removeEventListener('pointercancel', clearPress, true)
    document.removeEventListener('visibilitychange', sync)
  })

  return { step, live, waiting, manual, select }
}
