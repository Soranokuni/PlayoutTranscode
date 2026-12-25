<template>
  <div class="settings">
    <nav :aria-label="t('settings.title')" @keydown="onArrow">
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
          <i v-if="unsaved(id)" :title="t('settings.dirty')"><span class="sr">{{ t('settings.dirty') }}</span></i>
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
      <button ref="saveButton" class="btn btn--primary" :disabled="saving || !dirty" :title="t('settings.saveKey')" @click="stay(() => save())">
        <AppIcon name="save" />{{ t(saving ? 'settings.saving' : 'settings.save') }}
      </button>
    </footer>
    <ConfirmDialog
      :open="!!lockout"
      :title="t('server.ask')"
      :body="askBody"
      :detail="t('server.askDetail')"
      :confirm-label="t('server.askOk')"
      :busy="saving"
      @confirm="stay(() => save(true))"
      @cancel="stay(() => (lockout = null))"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, defineAsyncComponent, onMounted, onUnmounted, ref, watch } from 'vue'
import ConfirmDialog from '../components/ConfirmDialog.vue'
import AppIcon from '../components/ui/AppIcon.vue'
import FoldersSection from '../components/settings/FoldersSection.vue'
import LogSection from '../components/settings/LogSection.vue'
import LookSection from '../components/settings/LookSection.vue'
import NoticesSection from '../components/settings/NoticesSection.vue'
import QualitySection from '../components/settings/QualitySection.vue'
import ServiceSection from '../components/settings/ServiceSection.vue'
import { t } from '../i18n'
import { stayNear } from '../lib/focus'
import type { SettingsSection } from '../lib/route'
import { useConfigForm } from '../composables/useConfigForm'
import { useNotifications } from '../composables/useNotifications'
import { useStream } from '../composables/useEventStream'

const props = defineProps<{ section: SettingsSection }>()
const emit = defineEmits<{ open: [section: SettingsSection] }>()

const GROUPS: { head?: 'settings.technical'; ids: SettingsSection[] }[] = [
  { ids: ['folders', 'quality', 'service', 'notices', 'look'] },
  { head: 'settings.technical', ids: ['database', 'log'] },
]
const PARTS = {
  folders: FoldersSection,
  quality: QualitySection,
  service: ServiceSection,
  notices: NoticesSection,
  look: LookSection,
  // Large, and rarely opened.
  database: defineAsyncComponent(() => import('../components/DbViewer.vue')),
  log: LogSection,
}

const { fetchConfig } = useStream()
const { form, dirty, saving, saveError, lockout, nextAddress, save, discard } = useConfigForm()
const notices = useNotifications()
/** The notices are saved by themselves, so the bar below says nothing of them. */
const unsaved = (id: SettingsSection) => id === 'notices' && notices.dirty.value && props.section !== id
const isForm = computed(() => ['folders', 'quality', 'service'].includes(props.section))
const askBody = computed(() => {
  const what = lockout.value ?? []
  return [
    what.some((x) => x === 'web_port' || x === 'bind_address') && t('server.askAddress', { url: nextAddress.value }),
    what.includes('api_token') && t(form.value.api_token ? 'server.askKey' : 'server.askNoKey'),
    what.includes('allowed_hosts') && t('server.askHosts'),
  ].filter(Boolean).join(' ')
})

const body = ref<HTMLElement | null>(null)
watch(() => props.section, () => body.value?.scrollTo(0, 0))

/** Both buttons go away when they have done their work, and the focus with them. */
const stay = (work: () => unknown) => stayNear(work, () => (saveButton.value?.disabled === false ? saveButton.value : body.value))
const saveButton = ref<HTMLButtonElement | null>(null)

/** Up and down go through the list, as the arrows of the bar above do. */
function onArrow(e: KeyboardEvent) {
  const ids = GROUPS.flatMap((g) => g.ids)
  const at = ids.indexOf(props.section)
  const to = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: -1 }[e.key]
  if (to === undefined) return
  e.preventDefault()
  const next = (to + ids.length) % ids.length
  emit('open', ids[next]!)
  ;(e.currentTarget as HTMLElement).querySelectorAll('button')[next]?.focus()
}

function onKey(e: KeyboardEvent) {
  if (!(e.ctrlKey || e.metaKey) || e.code !== 'KeyS') return
  e.preventDefault()
  if (props.section === 'notices') {
    if (notices.dirty.value) void stay(notices.save)
  } else if (dirty.value) void stay(() => save())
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
nav button i {
  display: inline-block;
  width: 8px;
  height: 8px;
  margin-left: var(--space-1);
  overflow: hidden;
  border-radius: 50%;
  background: var(--status-warning);
}
.sr {
  position: absolute;
  width: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
.body {
  min-width: 0;
  overflow: auto;
  /* The notices have their save bar inside, over the end of the page. */
  scroll-padding-bottom: 64px;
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
