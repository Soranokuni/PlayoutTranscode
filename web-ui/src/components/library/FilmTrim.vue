<template>
  <div
    ref="strip"
    class="strip"
    role="group"
    :aria-label="t('trim.title')"
    @pointerdown="onDown"
    @pointermove="onMove"
    @pointerup="dragging = null"
    @pointercancel="dragging = null"
  >
    <div class="film" :style="film ? { backgroundImage: `url(${film})` } : undefined" />
    <i
      v-for="(m, i) in marks"
      :key="i"
      :class="['mark', m.kind]"
      :style="{ left: `${share(m.from)}%`, width: `max(4px, ${share(m.to - m.from)}%)` }"
      :title="m.label"
    />
    <div class="cut-off left" :style="{ width: `${share(from)}%` }" />
    <div class="cut-off right" :style="{ width: `${100 - share(to)}%` }" />
    <b
      v-for="h in handles"
      :key="h.id"
      class="handle"
      role="slider"
      tabindex="0"
      :aria-label="h.label"
      aria-valuemin="0"
      :aria-valuemax="clip.duration_ms"
      :aria-valuenow="h.at"
      :aria-valuetext="exactClock(h.at)"
      :style="{ left: `${share(h.at)}%` }"
      @pointerdown.stop="onHandle($event, h.id)"
      @keydown="onKey($event, h.id)"
    />
    <s :style="{ left: `${share(at)}%` }" />
  </div>
</template>

<script setup lang="ts">
/** The whole file as a strip of film, with what the check found and the trim. */
import { computed, ref } from 'vue'
import { t } from '../../i18n'
import { frameMs, onFrame } from '../../lib/clips'
import { exactClock } from '../../lib/format'
import { marksOf } from '../../lib/spans'
import { useMedia } from '../../composables/useMedia'
import type { AssetRecord } from '../../composables/useEventStream'

const props = defineProps<{ clip: AssetRecord; at: number }>()
const from = defineModel<number>('from', { required: true })
const to = defineModel<number>('to', { required: true })
const emit = defineEmits<{ seek: [ms: number] }>()

const strip = ref<HTMLElement | null>(null)
const film = useMedia(() => props.clip.analysis?.filmstrip, ref(true))
const marks = computed(() => marksOf(props.clip))
const share = (ms: number) => (props.clip.duration_ms ? Math.min(100, Math.max(0, (ms / props.clip.duration_ms) * 100)) : 0)

type Edge = 'from' | 'to'
const handles = computed(() => [
  { id: 'from' as Edge, label: t('trim.in'), at: from.value },
  { id: 'to' as Edge, label: t('trim.out'), at: to.value },
])

/** At least one frame stays between the two. */
function put(edge: Edge, ms: number) {
  const frame = frameMs(props.clip)
  // A model still reads as before until the parent has drawn it again.
  if (edge === 'from') {
    const at = Math.min(onFrame(ms, props.clip), onFrame(to.value - frame, props.clip))
    from.value = at
    emit('seek', at)
  } else {
    const at = Math.max(onFrame(ms, props.clip), onFrame(from.value + frame, props.clip))
    to.value = at
    // The last frame that plays, not the one after it.
    emit('seek', onFrame(at - frame, props.clip))
  }
}

const dragging = ref<Edge | 'head' | null>(null)
function timeAt(e: PointerEvent) {
  const box = strip.value!.getBoundingClientRect()
  return ((e.clientX - box.left) / box.width) * props.clip.duration_ms
}
function onDown(e: PointerEvent) {
  if (e.button !== 0) return
  dragging.value = 'head'
  strip.value?.setPointerCapture(e.pointerId)
  onMove(e)
}
function onHandle(e: PointerEvent, edge: Edge) {
  if (e.button !== 0) return
  dragging.value = edge
  ;(e.currentTarget as HTMLElement).focus()
  strip.value?.setPointerCapture(e.pointerId)
}
function onMove(e: PointerEvent) {
  if (!dragging.value) return
  if (dragging.value === 'head') emit('seek', onFrame(timeAt(e), props.clip))
  else put(dragging.value, timeAt(e))
}

function onKey(e: KeyboardEvent, edge: Edge) {
  const now = edge === 'from' ? from.value : to.value
  const step = e.shiftKey ? 1000 : frameMs(props.clip)
  const going: Record<string, number> = {
    ArrowLeft: now - step, ArrowDown: now - step, ArrowRight: now + step, ArrowUp: now + step,
    PageDown: now - 10_000, PageUp: now + 10_000, Home: 0, End: props.clip.duration_ms,
  }
  const ms = going[e.key]
  if (ms === undefined) return
  e.preventDefault()
  e.stopPropagation()
  put(edge, ms)
}
</script>

<style scoped>
.strip {
  position: relative;
  margin: 0 6px;
  touch-action: none;
  cursor: pointer;
}
.film {
  height: 46px;
  border-radius: var(--radius-md);
  background: var(--surface-inset) 0 0 / 100% 100% no-repeat;
}
.mark {
  position: absolute;
  top: -4px;
  bottom: -4px;
  border: 2px solid var(--mark);
  border-radius: 3px;
  background: color-mix(in srgb, var(--mark) 35%, transparent);
  --mark: var(--status-warning);
}
.mark.silence {
  top: auto;
  height: 14px;
  --mark: var(--status-processing);
}
.cut-off {
  position: absolute;
  top: 0;
  bottom: 0;
  background: rgb(0 0 0 / 0.72);
  pointer-events: none;
}
.left {
  left: 0;
}
.right {
  right: 0;
}
.handle {
  position: absolute;
  z-index: 2;
  top: -3px;
  bottom: -3px;
  width: 10px;
  margin-left: -5px;
  border-radius: 3px;
  background: var(--accent-primary);
  box-shadow: 0 0 0 1px var(--surface-panel);
  cursor: ew-resize;
}
/* Easier to hit than it looks. */
.handle::after {
  content: '';
  position: absolute;
  inset: -4px -6px;
}
s {
  position: absolute;
  top: -5px;
  bottom: -5px;
  width: 2px;
  background: var(--status-onair);
  pointer-events: none;
}
</style>
