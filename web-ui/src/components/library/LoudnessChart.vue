<template>
  <figure v-if="points.length > 1" class="chart">
    <figcaption>
      <b>{{ t('loud.title') }}</b><span class="muted">{{ t('loud.unit') }}</span>
      <span class="push num" role="status">{{ readout }}</span>
    </figcaption>
    <div
      class="plot"
      role="slider"
      tabindex="0"
      :aria-label="t('loud.title')"
      aria-valuemin="0"
      :aria-valuemax="clip.duration_ms"
      :aria-valuenow="Math.round(timeOf(at ?? 0))"
      :aria-valuetext="readout"
      :title="t('loud.hint')"
      @pointermove="onPoint"
      @pointerleave="at = null"
      @click="at !== null && $emit('seek', timeOf(at))"
      @keydown="onKey"
      @blur="at = null"
    >
      <svg :viewBox="`0 0 ${points.length - 1} ${H}`" preserveAspectRatio="none" aria-hidden="true">
        <rect v-if="target !== null" class="band" x="0" :y="y(target + 1)" :width="points.length - 1" :height="y(target - 1) - y(target + 1)" />
        <path class="line" :d="line" />
      </svg>
      <span v-if="target !== null" class="aim" :style="{ top: `${y(target + 1)}%` }">{{ t('loud.target', { n: number(target) }) }}</span>
      <i v-if="at !== null" class="cross" :style="{ left: `${(at / (points.length - 1)) * 100}%` }">
        <u v-if="points[at] !== null" :style="{ top: `${y(points[at]!)}%` }" />
      </i>
    </div>
    <div class="axis num muted" aria-hidden="true">
      <span>0:00</span><span>{{ clock(clip.duration_ms / 2) }}</span><span>{{ clock(clip.duration_ms) }}</span>
    </div>
  </figure>
</template>

<script setup lang="ts">
/** How loud the file is from its start to its end, next to what it aims for. */
import { computed, onUnmounted, ref } from 'vue'
import { call } from '../../api/call'
import { t } from '../../i18n'
import { clock, number } from '../../lib/format'
import { useStream, type AssetRecord } from '../../composables/useEventStream'

const props = defineProps<{ clip: AssetRecord }>()
const emit = defineEmits<{ seek: [ms: number] }>()

/** The plot is a percentage high, from the loud top to the quiet bottom. */
const H = 100
const TOP = -12
const BOTTOM = -41
const y = (lufs: number) => Math.min(H, Math.max(0, ((TOP - lufs) / (TOP - BOTTOM)) * H))

interface Wave {
  loudness: (number | null)[]
  loudness_step_ms: number
}
/** More than the plot has pixels for says nothing. */
const MOST = 300
const points = ref<(number | null)[]>([])
const stepMs = ref(1)
const asked = new AbortController()
onUnmounted(() => asked.abort())
const path = props.clip.analysis?.waveform
if (path?.startsWith('/api/')) {
  void call<Wave>(path, { signal: asked.signal }).then((r) => {
    const all = r.data.loudness
    if (!r.ok || !Array.isArray(all) || !(r.data.loudness_step_ms! > 0)) return
    const each = Math.ceil(all.length / MOST)
    const out: (number | null)[] = []
    for (let i = 0; i < all.length; i += each) {
      const some = all.slice(i, i + each).filter((v) => v !== null)
      out.push(some.length ? some.reduce((a, b) => a + b, 0) / some.length : null)
    }
    points.value = out
    stepMs.value = r.data.loudness_step_ms! * each
  })
}

const line = computed(() => {
  let d = ''
  let drawing = false
  points.value.forEach((v, i) => {
    if (v !== null) d += `${drawing ? 'L' : 'M'}${i} ${y(v).toFixed(1)}`
    drawing = v !== null
  })
  return d
})

/** What the service aims for now. A file from before a change may differ. */
const { config } = useStream()
const target = computed(() => {
  const audio = config.value?.audio_policy
  const usual = { ebu_r128: -23, atsc_a85: -24 }[(audio?.mode ?? 'ebu_r128') as string]
  return usual === undefined ? null : (audio?.target_lufs ?? usual)
})

const at = ref<number | null>(null)
const timeOf = (i: number) => Math.min(props.clip.duration_ms, i * stepMs.value)
const readout = computed(() => {
  if (at.value === null) {
    const { output_lufs: all, integrated_lufs: source } = props.clip.loudness ?? {}
    return [
      typeof all === 'number' && t('loud.average', { n: number(all, 1) }),
      typeof source === 'number' && t('loud.source', { n: number(source, 1) }),
    ].filter(Boolean).join(' · ')
  }
  const v = points.value[at.value]
  return `${clock(timeOf(at.value))} · ${typeof v === 'number' ? `${number(v, 1)} LUFS` : t('loud.quiet')}`
})

function onPoint(e: PointerEvent) {
  const box = (e.currentTarget as HTMLElement).getBoundingClientRect()
  const last = points.value.length - 1
  at.value = Math.min(last, Math.max(0, Math.round(((e.clientX - box.left) / box.width) * last)))
}
function onKey(e: KeyboardEvent) {
  const last = points.value.length - 1
  const now = at.value ?? 0
  if (e.key === 'Enter') return emit('seek', timeOf(now))
  const by = e.shiftKey ? 10 : 1
  const to: Record<string, number> = { ArrowLeft: now - by, ArrowRight: now + by, Home: 0, End: last }
  const next = to[e.key]
  if (next === undefined) return
  e.preventDefault()
  at.value = Math.min(last, Math.max(0, next))
}
</script>

<style scoped>
.chart {
  padding: var(--space-3);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  font-size: var(--fs-sm);
}
figcaption {
  display: flex;
  align-items: baseline;
  gap: var(--space-2);
  margin-bottom: var(--space-2);
}
.plot {
  position: relative;
  height: 116px;
  border-bottom: 1px solid var(--border-subtle);
  cursor: crosshair;
}
svg {
  display: block;
  width: 100%;
  height: 100%;
}
.band {
  fill: color-mix(in srgb, var(--status-ready) 26%, transparent);
  stroke: color-mix(in srgb, var(--status-ready) 80%, var(--text-primary));
  stroke-width: 1px;
  vector-effect: non-scaling-stroke;
}
.line {
  fill: none;
  stroke: var(--accent-primary);
  stroke-linejoin: round;
  stroke-width: 2px;
  vector-effect: non-scaling-stroke;
}
.aim {
  position: absolute;
  right: 0;
  padding: 0 4px;
  transform: translateY(-100%);
  border-radius: 3px;
  background: color-mix(in srgb, var(--surface-panel) 80%, transparent);
  color: var(--text-secondary);
  font-size: var(--fs-xs);
  pointer-events: none;
}
.cross {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 1px;
  background: var(--text-secondary);
  pointer-events: none;
}
.cross u {
  position: absolute;
  left: -4px;
  width: 9px;
  height: 9px;
  transform: translateY(-50%);
  border: 2px solid var(--surface-panel);
  border-radius: 50%;
  background: var(--accent-primary);
}
.axis {
  display: flex;
  justify-content: space-between;
  margin-top: 4px;
  font-size: var(--fs-xs);
}
</style>
