<template>
  <div class="card log">
    <div class="card-head">
      <h2>{{ t('settings.log') }}</h2>
      <SegControl v-model="filter" :label="t('log.filter')" :options="filters" />
      <span class="push muted small num">{{ visible.length }} / {{ logLines.length }}</span>
      <button class="btn btn--sm" :aria-pressed="paused" @click="paused = !paused">
        <AppIcon :name="paused ? 'play' : 'pause'" :size="14" />{{ t(paused ? 'log.resume' : 'log.pause') }}
      </button>
      <button class="btn btn--sm btn--ghost" @click="clearLogs">{{ t('log.clear') }}</button>
    </div>
    <div ref="view" class="lines" tabindex="0" role="log" aria-live="off" :aria-label="t('settings.log')" @scroll="onScroll">
      <p v-if="!visible.length" class="empty">{{ t('log.empty') }}</p>
      <div v-for="line in visible" :key="line.seq" :class="level(line.text)">{{ line.text }}</div>
    </div>
    <button v-if="fresh" class="btn btn--sm btn--primary jump" @click="toEnd">
      <AppIcon name="arrow-down" :size="14" />{{ t('log.new', { n: fresh }) }}
    </button>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import SegControl from '../ui/SegControl.vue'
import { t } from '../../i18n'
import { useStream, type LogLine } from '../../composables/useEventStream'

const { logLines, setLogPolling, clearLogs } = useStream()

const FILTERS = ['all', 'warn', 'error', 'audit'] as const
const filter = ref<(typeof FILTERS)[number]>('all')
const filters = computed(() => FILTERS.map((value) => ({ value, label: t(`log.${value}`) })))

function level(line: string): string {
  if (line.includes('[ERROR]') || line.includes('error:')) return 'error'
  if (line.includes('[WARN]')) return 'warn'
  return ''
}

const paused = ref(false)
const frozen = ref<LogLine[]>([])
const visible = computed(() => {
  const lines = paused.value ? frozen.value : logLines.value
  if (filter.value === 'all') return lines
  if (filter.value === 'audit') return lines.filter((l) => /audit/i.test(l.text))
  return lines.filter((l) => level(l.text) === filter.value)
})

// The page follows the log only while its end is on screen: whoever went up to
// read an error stays there.
const view = ref<HTMLElement | null>(null)
const atEnd = ref(true)
const fresh = ref(0)

function scrollDown() {
  if (view.value) view.value.scrollTop = view.value.scrollHeight
}
function onScroll() {
  const el = view.value
  if (!el) return
  atEnd.value = el.scrollHeight - el.scrollTop - el.clientHeight <= 24
  if (atEnd.value && !paused.value) fresh.value = 0
}
function toEnd() {
  paused.value = false
  atEnd.value = true
  fresh.value = 0
  void nextTick(scrollDown)
}
watch(paused, (on) => {
  frozen.value = on ? logLines.value : []
  if (!on) toEnd()
})
watch(filter, () => atEnd.value && void nextTick(scrollDown))
watch(logLines, (lines, before) => {
  if (paused.value || !atEnd.value) {
    // By number: once the 500 lines are full, the length never changes.
    const last = before[before.length - 1]?.seq ?? 0
    fresh.value += lines.filter((l) => l.seq > last).length
  } else void nextTick(scrollDown)
})

onMounted(() => {
  setLogPolling(true)
  scrollDown()
})
onUnmounted(() => setLogPolling(false))
</script>

<style scoped>
.log {
  position: relative;
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 320px;
}
.lines {
  flex: 1;
  min-height: 0;
  padding: var(--space-3);
  overflow: auto;
  border-radius: var(--radius-lg);
  background: var(--surface-inset);
  font: var(--fs-xs) / 1.6 var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.lines .warn {
  color: color-mix(in srgb, var(--status-warning) 70%, var(--text-primary));
}
.lines .error {
  color: color-mix(in srgb, var(--status-error) 70%, var(--text-primary));
}
.jump {
  position: absolute;
  bottom: var(--space-6);
  left: 50%;
  transform: translateX(-50%);
}
</style>
