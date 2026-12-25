<template>
  <div :class="['meter-row', { tall }]">
    <div
      :class="['meter', { tall, film }]"
      :style="film ? { backgroundImage: `url(${film})` } : undefined"
      role="progressbar"
      :aria-label="label"
      aria-valuemin="0"
      aria-valuemax="100"
      :aria-valuenow="determinate ? Math.round(shown) : undefined"
    >
      <i :class="{ guess: !determinate }" :style="determinate ? { width: `${shown}%` } : undefined" />
    </div>
    <span class="num">{{ text }}</span>
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import { t } from '../i18n'
import { clock, speed as readable } from '../lib/format'

const props = defineProps<{
  label: string
  percent: number
  determinate: boolean
  speed?: string
  durationMs?: number
  currentTimeMs?: number
  tall?: boolean
  /** Pictures of the file, for the progress to go over. */
  film?: string | null
}>()

const shown = computed(() => Math.min(100, Math.max(0, props.percent || 0)))

const left = computed(() => {
  const rate = parseFloat(props.speed || '')
  if (!props.determinate || shown.value <= 0 || shown.value >= 100 || !(rate > 0)) return ''
  if (!props.durationMs || !props.currentTimeMs) return ''
  const ms = (props.durationMs - props.currentTimeMs) / rate
  return ms > 0 ? t('queue.left', { time: clock(ms) }) : ''
})

const text = computed(() =>
  [props.determinate ? `${Math.round(shown.value)}%` : t('queue.analyzing'), left.value, readable(props.speed)]
    .filter(Boolean)
    .join(' · '),
)
</script>

<style scoped>
.meter-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  color: var(--text-secondary);
  font-size: var(--fs-xs);
  white-space: nowrap;
}
/* The room of the film, also before it is there: nothing moves when it comes. */
.meter-row.tall {
  min-height: 44px;
}
.meter {
  flex: 1;
  min-width: 80px;
  height: 6px;
  overflow: hidden;
  border-radius: var(--radius-pill);
  background: var(--border-medium);
}
.meter.tall {
  height: 14px;
}
.meter i {
  display: block;
  height: 100%;
  background: var(--accent-primary);
}
/* What is done is seen, the rest is in the shade. */
.meter.film {
  height: 44px;
  border-radius: var(--radius-md);
  background-size: 100% 100%;
}
.meter.film i {
  border-right: 3px solid var(--accent-primary);
  background: none;
  box-shadow: 0 0 0 9999px color-mix(in srgb, var(--bg-primary) 68%, transparent);
}
.meter i.guess {
  width: 30%;
  animation: guess 1.4s var(--ease-in-out) infinite alternate;
}
@keyframes guess {
  to {
    transform: translateX(233%);
  }
}
</style>
