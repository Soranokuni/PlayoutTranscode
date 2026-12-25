<template>
  <section class="card" :aria-label="t('home.speed')">
    <h2>{{ t('home.speed') }}</h2>
    <p v-if="!overview" class="muted">{{ t(failed ? 'home.noNumbers' : 'home.counting') }}</p>
    <template v-else>
      <p class="big">
        {{ whole === null ? '—' : `${number(whole, 1)}×` }}
        <span>{{ t(whole === null ? 'home.noWork' : 'home.faster') }}</span>
      </p>
      <!-- One stop for Tab, and the arrows go from hour to hour. -->
      <div
        class="bars"
        role="slider"
        tabindex="0"
        :aria-label="t('home.speedHours')"
        aria-valuemin="0"
        :aria-valuemax="hours.length - 1"
        :aria-valuenow="at ?? hours.length - 1"
        :aria-valuetext="said(hours[at ?? hours.length - 1])"
        @keydown="onKey"
        @focus="at ??= hours.length - 1"
        @blur="at = null"
        @pointerleave="at = null"
      >
        <i v-for="(h, i) in hours" :key="h.start" :class="{ on: i === at }" @pointerenter="at = i">
          <b :style="{ height: `${((h.speed ?? 0) / most) * 100}%` }" />
        </i>
      </div>
      <p class="axis num">
        <span>{{ hour(hours[0]) }}</span>
        <span>{{ at === null ? t('home.perHour') : said(hours[at]) }}</span>
        <span>{{ hour(hours[hours.length - 1]) }}</span>
      </p>
    </template>
  </section>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue'
import { t } from '../../i18n'
import { number, when } from '../../lib/format'
import type { Overview } from '../../composables/useOverview'

type Hour = Overview['hours'][number]
const props = defineProps<{ overview: Overview | null; failed: boolean }>()

const hours = computed(() => props.overview?.hours ?? [])
const most = computed(() => Math.max(1, ...hours.value.map((h) => h.speed ?? 0)))
const whole = computed(() => {
  const sum = (of: 'media_ms' | 'work_ms') => hours.value.reduce((all, h) => all + h[of], 0)
  return sum('work_ms') > 0 ? sum('media_ms') / sum('work_ms') : null
})

const at = ref<number | null>(null)
const hour = (h?: Hour) => when(h?.start).split(' ').pop() ?? ''
const said = (h?: Hour) =>
  h ? `${hour(h)} · ${h.speed === null ? t('home.hourIdle') : `${number(h.speed, 1)}×`}` : ''

function onKey(e: KeyboardEvent) {
  const last = hours.value.length - 1
  const now = at.value ?? last
  const to = { ArrowLeft: now - 1, ArrowDown: now - 1, ArrowRight: now + 1, ArrowUp: now + 1, Home: 0, End: last }[e.key]
  if (to === undefined) return
  e.preventDefault()
  at.value = Math.min(last, Math.max(0, to))
}
</script>

<style scoped>
.bars {
  display: flex;
  gap: 2px;
  height: 64px;
  margin-top: var(--space-3);
  border-bottom: 1px solid var(--border-medium);
}
.bars i {
  display: flex;
  flex: 1;
  align-items: flex-end;
}
.bars b {
  width: 100%;
  border-radius: 3px 3px 0 0;
  background: var(--accent-primary);
}
.bars .on b {
  background: var(--text-primary);
}
.axis {
  display: flex;
  justify-content: space-between;
  gap: var(--space-2);
  margin-top: var(--space-1);
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
@media (min-width: 1700px) {
  .bars {
    height: 120px;
  }
}
</style>
