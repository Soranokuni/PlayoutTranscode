<template>
  <div v-if="notices.length" class="notices">
    <div v-for="n in notices" :key="n.id" :class="['notice', n.tone]" :role="n.tone === 'bad' ? 'alert' : 'status'">
      <AppIcon :name="n.busy ? 'processing' : 'alert'" :class="{ spin: n.busy }" />
      <span>{{ n.text }}</span>
      <button v-if="n.action" class="btn btn--sm" :disabled="n.action.off" @click="press(n.action.run)">
        {{ n.action.label }}
      </button>
    </div>
  </div>
</template>

<script setup lang="ts">
/** What has to be seen on every page, each with its way out next to it. */
import { computed } from 'vue'
import AppIcon from './ui/AppIcon.vue'
import { t } from '../i18n'
import { when } from '../lib/format'
import { stayNear } from '../lib/focus'
import { go, page, section } from '../lib/route'
import { useActions } from '../composables/useActions'
import { useStream } from '../composables/useEventStream'

interface Notice {
  id: string
  tone: 'warn' | 'bad'
  text: string
  busy?: boolean
  action?: { label: string; run: () => unknown; off: boolean }
}

const { serviceStatus, config, linkState, toolchain, toolchainKnown, downloading } = useStream()
const { serviceBusy, queueBusy, waitingCount, start, askRestart, fullSpeed, pauseQueue, stopWaiting, downloadFfmpeg } = useActions()

const press = (run: () => unknown) => stayNear(run, () => document.querySelector<HTMLElement>('main'))
const notices = computed<Notice[]>(() => {
  const out: Notice[] = []
  const s = serviceStatus.value
  if (linkState.value === 'offline') return [{ id: 'offline', tone: 'bad', text: t('notice.offline') }]
  if (downloading.value) out.push({ id: 'ffmpeg', tone: 'warn', busy: true, text: t('notice.downloading') })
  else if (toolchainKnown.value && !(toolchain.value.ffmpeg_found && toolchain.value.ffprobe_found)) {
    out.push({
      id: 'ffmpeg',
      tone: 'bad',
      text: t('notice.noFfmpeg'),
      action: { label: t('notice.downloadFfmpeg'), run: downloadFfmpeg, off: false },
    })
  }
  if (!s) return out

  if (s.waiting_for_folder) {
    out.push({
      id: 'start',
      tone: 'bad',
      text: [t('notice.waitsFolder'), s.start_error].filter(Boolean).join(' '),
      action: { label: t('notice.stopWaiting'), run: stopWaiting, off: serviceBusy.value },
    })
  } else if (s.start_error) out.push({ id: 'start', tone: 'bad', text: s.start_error })
  if (s.state === 'stopped' && !s.waiting_for_folder) {
    out.push({
      id: 'stopped',
      tone: 'bad',
      text: t('notice.stopped'),
      action: { label: t('common.start'), run: start, off: serviceBusy.value },
    })
  }
  if (s.restart_required) {
    out.push({
      id: 'restart',
      tone: 'warn',
      text: t('notice.restart'),
      action: { label: t('notice.restartNow'), run: askRestart, off: serviceBusy.value },
    })
  }

  if (config.value?.server?.restart_needed) {
    out.push({
      id: 'server',
      tone: 'warn',
      text: t('notice.serverRestart'),
      action: { label: t('notice.see'), run: () => go('settings', 'service'), off: page.value === 'settings' && section.value === 'service' },
    })
  }

  const g = s.air_guard
  if (g?.mode === 'guarded') {
    const limit =
      g.cpu_limit === 'refused' ? t('notice.limitThreads') : t('notice.limitCpu', { percent: g.cpu_percent ?? 0 })
    out.push({
      id: 'air',
      tone: 'warn',
      text: t(g.contact_lost ? 'notice.contactLost' : 'notice.onAir', { limit }),
      action: g.contact_lost ? { label: t('notice.fullSpeed'), run: fullSpeed, off: serviceBusy.value } : undefined,
    })
  }

  // A pause nobody remembers looks like an ingest that hangs.
  if (s.queue?.paused) {
    const since = when(s.queue.paused_since)
    const text = [
      since ? t('notice.queuePausedSince', { when: since }) : t('notice.queuePaused'),
      waitingCount.value ? t('notice.queueWaits', { n: waitingCount.value }) : '',
      t('notice.queueUntil'),
    ]
    out.push({
      id: 'paused',
      tone: 'warn',
      text: text.filter(Boolean).join(' '),
      action: { label: t('service.resume'), run: () => pauseQueue(false), off: queueBusy.value },
    })
  }
  return out
})
</script>

<style scoped>
.notices {
  flex: none;
}
.notice {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  min-height: 40px;
  padding: var(--space-1) var(--space-4);
  border-bottom: 1px solid color-mix(in srgb, var(--tone) 45%, transparent);
  background: color-mix(in srgb, var(--tone) 13%, var(--bg-primary));
  font-size: var(--fs-sm);
  line-height: var(--lh-body);
}
.notice > svg {
  color: color-mix(in srgb, var(--tone) 75%, var(--text-primary));
}
.notice span {
  overflow-wrap: anywhere;
}
.notice .btn {
  margin-left: auto;
  flex: none;
}
.warn { --tone: var(--status-warning); }
.bad { --tone: var(--status-error); }
</style>
