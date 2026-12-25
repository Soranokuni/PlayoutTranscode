<template>
  <TopBar :page="page" :pages="pages" :can-upload="gate === 'open'" @go="go($event as PageId)" @status="go('settings', 'service')" @upload="upload" />
  <NoticeBars v-if="!authRequired" />
  <main ref="main" tabindex="-1" :class="{ padded: page !== 'settings' || gate !== 'open' }">
    <TokenGate v-if="gate === 'token'" />
    <p v-else-if="gate === 'loading'" class="empty">{{ t('first.loading') }}</p>
    <FirstRun v-else-if="gate === 'first'" @done="firstRun = false" />
    <HomePage v-else-if="page === 'home'" />
    <LibraryPage v-else-if="page === 'library'" />
    <QueuePage v-else-if="page === 'queue'" />
    <SettingsPage v-else :section="section" @open="go('settings', $event)" />
  </main>
  <ConfirmDialog
    :open="actions.question.value !== null"
    :title="actions.question.value?.title ?? ''"
    :body="actions.question.value?.body ?? ''"
    :detail="actions.question.value?.detail"
    :confirm-label="actions.question.value?.label ?? ''"
    :busy="answering"
    @confirm="answer"
    @cancel="actions.question.value = null"
  />
  <ToastHost />
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, provide, ref, watch, watchEffect } from 'vue'
import ConfirmDialog from './components/ConfirmDialog.vue'
import FirstRun from './components/FirstRun.vue'
import NoticeBars from './components/NoticeBars.vue'
import TokenGate from './components/TokenGate.vue'
import TopBar from './components/TopBar.vue'
import ToastHost from './components/ui/ToastHost.vue'
import HomePage from './pages/HomePage.vue'
import LibraryPage from './pages/LibraryPage.vue'
import QueuePage from './pages/QueuePage.vue'
import SettingsPage from './pages/SettingsPage.vue'
import { t } from './i18n'
import { go, page, PAGES, section, type PageId } from './lib/route'
import { actionsKey, createActions } from './composables/useActions'
import { configFormKey, createConfigForm } from './composables/useConfigForm'
import { streamKey, useEventStream } from './composables/useEventStream'
import { useNotifications } from './composables/useNotifications'
import { uploading, uploadsOpen } from './composables/useUploads'

const stream = useEventStream()
const actions = createActions(stream)
const settings = createConfigForm(stream)
provide(streamKey, stream)
provide(actionsKey, actions)
provide(configFormKey, settings)
const { authRequired, config } = stream

const pages = computed(() => PAGES.map((id) => ({ id, label: t(`nav.${id}`) })))
watchEffect(() => (document.title = t('app.title')))

function upload() {
  uploadsOpen.value = true
  if (page.value !== 'library') go('library')
}

const loaded = ref(false)
const firstRun = ref(false)
const gate = computed(() => {
  if (authRequired.value) return 'token'
  if (!loaded.value) return 'loading'
  return firstRun.value ? 'first' : 'open'
})

let again = 0
/** Only the service can say that this is a first run. No answer is not one. */
async function load() {
  window.clearTimeout(again)
  const cfg = await stream.fetchConfig()
  if (cfg) firstRun.value = !cfg.initialized
  else if (!authRequired.value && !config.value) again = window.setTimeout(load, 3000)
  if (cfg || config.value) loaded.value = true
}

// Not an event of the form that asks for the key: it is off the page by the
// time the first answers with the new key are here.
watch(authRequired, (asked) => {
  if (!asked) void load()
})

/** Another page starts at its top, and takes the focus when the button that
 *  opened it went away with the old one. */
const main = ref<HTMLElement | null>(null)
watch(page, async () => {
  main.value?.scrollTo(0, 0)
  await nextTick()
  if (!document.activeElement || document.activeElement === document.body) main.value?.focus({ preventScroll: true })
})

const answering = ref(false)
async function answer() {
  const q = actions.question.value
  if (!q || answering.value) return
  answering.value = true
  try {
    await q.run()
  } finally {
    answering.value = false
    actions.question.value = null
  }
}

const notices = useNotifications()
function onLeave(e: BeforeUnloadEvent) {
  if (settings.dirty.value || notices.dirty.value || uploading.value) e.preventDefault()
}
onMounted(() => {
  void load()
  window.addEventListener('beforeunload', onLeave)
})
onUnmounted(() => {
  window.clearTimeout(again)
  window.removeEventListener('beforeunload', onLeave)
})
</script>

<style>
#app {
  display: flex;
  flex-direction: column;
}
main {
  flex: 1;
  min-height: 0;
  overflow: auto;
  position: relative;
}
main:focus {
  outline: none;
}
main.padded {
  padding: var(--space-4);
}
</style>
