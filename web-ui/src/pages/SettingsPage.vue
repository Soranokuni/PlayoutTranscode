<template>
  <div class="settings">
    <nav :aria-label="t('settings.title')">
      <template v-for="group in GROUPS" :key="group.ids[0]">
        <p v-if="group.head">{{ t(group.head) }}</p>
        <button
          v-for="id in group.ids"
          :key="id"
          type="button"
          :class="{ 'is-active': section === id }"
          :aria-current="section === id ? 'page' : undefined"
          @click="$emit('open', id)"
        >
          {{ t(`settings.${id}`) }}
        </button>
      </template>
    </nav>
    <div ref="body" class="body" tabindex="-1">
      <div :class="['stack', { wide: !isForm }]">
        <component :is="PARTS[section]" />
      </div>
    </div>
    <footer v-if="isForm || dirty">
      <span v-if="saveError" class="field-error" role="alert">{{ saveError }}</span>
      <span v-else :class="dirty ? 'warn-text' : 'muted'" role="status">
        {{ t(dirty ? 'settings.dirty' : 'settings.clean') }}
      </span>
      <span class="push" />
      <button v-if="dirty" class="btn btn--ghost" :disabled="saving" @click="stay(discard)">{{ t('settings.discard') }}</button>
      <button class="btn btn--primary" :disabled="saving || !dirty" :title="t('settings.saveKey')" @click="stay(save)">
        <AppIcon name="save" />{{ t(saving ? 'settings.saving' : 'settings.save') }}
      </button>
    </footer>
  </div>
</template>

<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import AppIcon from '../components/ui/AppIcon.vue'
import FoldersSection from '../components/settings/FoldersSection.vue'
import LogSection from '../components/settings/LogSection.vue'
import LookSection from '../components/settings/LookSection.vue'
import QualitySection from '../components/settings/QualitySection.vue'
import ServiceSection from '../components/settings/ServiceSection.vue'
import { t } from '../i18n'
import type { SettingsSection } from '../lib/route'
import { useConfigForm } from '../composables/useConfigForm'
import { useStream } from '../composables/useEventStream'

const props = defineProps<{ section: SettingsSection }>()
defineEmits<{ open: [section: SettingsSection] }>()

const GROUPS: { head?: 'settings.technical'; ids: SettingsSection[] }[] = [
  { ids: ['folders', 'quality', 'service', 'look'] },
  { head: 'settings.technical', ids: ['database', 'log'] },
]
const PARTS = {
  folders: FoldersSection,
  quality: QualitySection,
  service: ServiceSection,
  look: LookSection,
  // Large, and rarely opened.
  database: defineAsyncComponent(() => import('../components/DbViewer.vue')),
  log: LogSection,
}

const { fetchConfig } = useStream()
const { dirty, saving, saveError, save, discard } = useConfigForm()
const isForm = computed(() => props.section === 'folders' || props.section === 'quality')

const body = ref<HTMLElement | null>(null)
watch(() => props.section, () => body.value?.scrollTo(0, 0))

/** Both buttons go away when they have done their work, and the focus with them. */
async function stay(work: () => unknown) {
  await work()
  await nextTick()
  if (!document.activeElement || document.activeElement === document.body) body.value?.focus({ preventScroll: true })
}

function onKey(e: KeyboardEvent) {
  if (!(e.ctrlKey || e.metaKey) || e.code !== 'KeyS') return
  e.preventDefault()
  if (dirty.value) void save()
}
onMounted(() => {
  void fetchConfig()
  window.addEventListener('keydown', onKey)
})
onUnmounted(() => window.removeEventListener('keydown', onKey))
</script>

<style scoped>
.settings {
  display: grid;
  grid-template: minmax(0, 1fr) auto / 200px minmax(0, 1fr);
  height: 100%;
}
nav {
  grid-row: 1 / -1;
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: var(--space-4) var(--space-3);
  overflow: auto;
  border-right: 1px solid var(--border-subtle);
}
nav p {
  margin: var(--space-4) var(--space-3) var(--space-1);
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
nav button {
  padding: var(--space-2) var(--space-3);
  border: 0;
  border-radius: var(--radius-md);
  background: none;
  font-size: var(--fs-sm);
  text-align: left;
  cursor: pointer;
}
nav button:hover {
  background: var(--bg-hover);
}
nav button.is-active {
  background: color-mix(in srgb, var(--accent-primary) 16%, transparent);
  font-weight: var(--fw-semibold);
}
.body {
  min-width: 0;
  overflow: auto;
  padding: var(--space-4);
}
.body:focus {
  outline: none;
}
.stack {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  max-width: 980px;
}
.stack.wide {
  max-width: none;
  height: 100%;
}
.stack :deep(.grid) {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: var(--space-3) var(--space-4);
}
footer {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-2) var(--space-4);
  border-top: 1px solid var(--border-subtle);
  background: var(--surface-panel-header);
  font-size: var(--fs-sm);
}
</style>
