<template>
  <header class="bar">
    <h1>{{ t('app.title') }}</h1>
    <nav class="seg main-nav" :aria-label="t('nav.sections')" @keydown="onArrow">
      <button
        v-for="p in pages"
        :key="p.id"
        type="button"
        :class="{ 'is-active': page === p.id }"
        :aria-current="page === p.id ? 'page' : undefined"
        @click="$emit('go', p.id)"
      >
        {{ p.label }}
      </button>
    </nav>
    <span class="push" />

    <button class="state" type="button" :title="hint" @click="$emit('status')">
      <!-- The shape says it too, for whoever cannot tell the colours apart. -->
      <i :class="['dot', state.tone]" aria-hidden="true" />
      {{ state.text }}
    </button>
    <button
      v-if="!authRequired"
      class="btn btn--ghost btn--sm"
      type="button"
      :disabled="queueBusy"
      :title="t(paused ? 'service.resumeHint' : 'service.pauseHint')"
      @click="pauseQueue(!paused)"
    >
      <AppIcon :name="paused ? 'play' : 'pause'" :size="14" />{{ t(paused ? 'service.resume' : 'service.pause') }}
    </button>
    <button v-if="canUpload" class="btn btn--primary btn--sm" type="button" @click="$emit('upload')">
      <AppIcon name="plus" :size="14" />{{ t('upload.button') }}
    </button>
    <SegControl
      :model-value="lang"
      :label="t('look.lang')"
      :options="[{ value: 'el', label: 'ΕΛ' }, { value: 'en', label: 'EN' }]"
      @update:model-value="setLang"
    />
  </header>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import AppIcon from './ui/AppIcon.vue'
import SegControl from './ui/SegControl.vue'
import { lang, setLang, t } from '../i18n'
import { useActions } from '../composables/useActions'
import { useStream } from '../composables/useEventStream'

const props = defineProps<{ page: string; pages: { id: string; label: string }[]; canUpload: boolean }>()
const emit = defineEmits<{ go: [id: string]; status: []; upload: [] }>()

const { linkState, serviceStatus, serviceRunning, authRequired } = useStream()
const { paused, queueBusy, pauseQueue } = useActions()

const state = computed(() => {
  if (authRequired.value) return { text: t('link.token'), tone: 'warn' }
  if (linkState.value === 'offline') return { text: t('link.offline'), tone: 'bad' }
  if (linkState.value === 'reconnecting') return { text: t('link.reconnecting'), tone: 'warn' }
  switch (serviceStatus.value?.state) {
    case 'starting':
      return { text: t('service.starting'), tone: 'warn' }
    case 'stopping':
      return { text: t('service.stopping'), tone: 'warn' }
    case 'stopped':
      return { text: t('service.stopped'), tone: 'bad' }
  }
  if (!serviceRunning.value) return { text: t('service.stopped'), tone: 'bad' }
  return paused.value ? { text: t('service.paused'), tone: 'warn' } : { text: t('service.running'), tone: 'ok' }
})

const hint = computed(() => {
  if (authRequired.value) return t('link.tokenHint')
  if (linkState.value === 'offline') return t('link.offlineHint')
  return linkState.value === 'live' ? t('service.openStatus') : t('link.downHint')
})

/** Arrows move between the sections, as they did between the tabs. */
function onArrow(e: KeyboardEvent) {
  const at = props.pages.findIndex((p) => p.id === props.page)
  const n = props.pages.length
  const to =
    { ArrowRight: (at + 1) % n, ArrowLeft: (at - 1 + n) % n, Home: 0, End: n - 1 }[e.key]
  const next = to === undefined ? undefined : props.pages[to]
  if (!next) return
  e.preventDefault()
  emit('go', next.id)
  ;(e.currentTarget as HTMLElement).querySelectorAll('button')[to!]?.focus()
}
</script>

<style scoped>
.bar {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  height: 52px;
  flex: none;
  padding: 0 var(--space-4);
  border-bottom: 1px solid var(--border-subtle);
  background: var(--surface-panel-header);
}
h1 {
  font-size: var(--fs-lg);
  font-weight: var(--fw-bold);
  white-space: nowrap;
}
.main-nav {
  flex-wrap: nowrap;
  margin-left: var(--space-3);
}
.main-nav button {
  height: 28px;
  padding: 0 var(--space-4);
  font-size: var(--fs-sm);
}
.state {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-1) var(--space-2);
  border: 0;
  border-radius: var(--radius-md);
  background: none;
  font-size: var(--fs-xs);
  white-space: nowrap;
  cursor: pointer;
}
.state:hover {
  background: var(--bg-hover);
}
.dot {
  width: 9px;
  height: 9px;
  background: var(--status-ready);
  border-radius: 50%;
}
.dot.warn {
  background: var(--status-warning);
  border-radius: 1px;
  transform: rotate(45deg);
}
.dot.bad {
  background: var(--status-error);
  border-radius: 1px;
}
</style>
