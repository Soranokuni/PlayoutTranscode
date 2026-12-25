<template>
  <div class="meter-row">
    <div
      :class="['meter', { tall }]"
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
