<template>
  <section class="card" :aria-label="t('home.space')">
    <h2>{{ t('home.space') }}</h2>
    <p v-if="!overview" class="muted">{{ t(failed ? 'home.noNumbers' : 'home.counting') }}</p>
    <template v-else>
      <p v-if="!overview.target" class="warn-text">{{ t('home.diskSilent') }}</p>
      <template v-else>
        <p class="big">
          {{ bytes(overview.target.free_bytes) }}
          <span>{{ t('home.freeOf', { all: bytes(overview.target.total_bytes) }) }}</span>
        </p>
        <div class="meter" aria-hidden="true"><i :class="{ low }" :style="{ width: `${used}%` }" /></div>
      </template>
      <p :class="['small', low ? 'warn-text' : 'muted']">{{ text }}</p>
      <p v-if="input" class="muted small">{{ input }}</p>
      <button class="btn btn--sm" @click="go('settings', 'database')">{{ t('fix.space') }}</button>
    </template>
  </section>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import { t } from '../../i18n'
import { bytes } from '../../lib/format'
import { go } from '../../lib/route'
import type { Overview } from '../../composables/useOverview'

const props = defineProps<{ overview: Overview | null; failed: boolean }>()

const used = computed(() => {
  const s = props.overview?.target
  return s && s.total_bytes > 0 ? (1 - s.free_bytes / s.total_bytes) * 100 : 0
})
const low = computed(() => used.value > 95 || (props.overview?.fill.days_left ?? 99) < 7)

const text = computed(() => {
  const o = props.overview
  if (!o) return ''
  const f = o.fill
  return [
    f.days_left === null
      ? t(f.per_day === 0 ? 'home.fillNone' : 'home.fillUnknown')
      : f.days_left < 1
        ? t('home.fillToday', { days: f.days })
        : t('home.fill', { n: f.days_left, days: f.days }),
    o.bin.assets ? (o.bin.bytes === null ? t('home.bin', { n: o.bin.assets }) : t('home.binBytes', { size: bytes(o.bin.bytes) })) : '',
  ]
    .filter(Boolean)
    .join(' ')
})
const input = computed(() => {
  const w = props.overview?.watch
  return w && !w.same_volume ? t('home.inputFree', { free: bytes(w.free_bytes), all: bytes(w.total_bytes) }) : ''
})
</script>

<style scoped>
.meter {
  height: 10px;
  margin: var(--space-3) 0;
  overflow: hidden;
  border-radius: var(--radius-pill);
  background: var(--border-medium);
}
.meter i {
  display: block;
  height: 100%;
  background: var(--accent-primary);
}
.meter i.low {
  background: var(--status-warning);
}
.btn {
  margin-top: var(--space-3);
}
</style>
