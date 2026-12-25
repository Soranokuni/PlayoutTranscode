<template>
  <div class="card">
    <h2>{{ t('state.head') }}</h2>
    <dl>
      <dt>{{ t('state.ingest') }}</dt>
      <dd>
        <span>{{ state }}</span>
        <button v-if="stopped" class="btn btn--sm btn--primary" :disabled="serviceBusy" @click="start">
          <AppIcon name="play" :size="14" />{{ t('common.start') }}
        </button>
        <template v-else>
          <button class="btn btn--sm" :disabled="serviceBusy || moving" @click="askRestart">
            <AppIcon name="refresh" :size="14" />{{ t('notice.restartNow') }}
          </button>
          <button class="btn btn--sm" :disabled="serviceBusy || moving" @click="askStop">
            <AppIcon name="stop" :size="14" />{{ t('common.stop') }}
          </button>
        </template>
      </dd>
      <dt>{{ t('state.link') }}</dt>
      <dd>
        <span>{{ t(`link.${linkState}`) }}</span>
        <span class="hint">{{ t(linkState === 'live' ? 'link.liveHint' : linkState === 'offline' ? 'link.offlineHint' : 'link.downHint') }}</span>
      </dd>
      <dt>{{ t('state.version') }}</dt>
      <dd>{{ health?.version ?? '—' }}</dd>
      <dt>{{ t('state.uptime') }}</dt>
      <dd>{{ health ? uptime(uptimeMs) : '—' }}</dd>
      <dt>{{ t('folders.watch') }}</dt>
      <dd class="mono small">{{ watchfolder?.watch_folder || '—' }}</dd>
      <dt>{{ t('folders.target') }}</dt>
      <dd class="mono small">{{ watchfolder?.target_folder || '—' }}</dd>
      <dt>{{ t('speed.concurrency') }}</dt>
      <dd>{{ watchfolder?.max_concurrency ?? '—' }}</dd>
      <dt>{{ t('state.ffmpeg') }}</dt>
      <dd>
        <span v-if="found" class="mono small">{{ toolVersion(toolchain.ffmpeg_version) || t('status.ready') }}</span>
        <span v-else-if="toolchainKnown" class="chip tone-bad">{{ t('state.ffmpegMissing') }}</span>
        <button class="btn btn--sm" :disabled="downloading" @click="downloadFfmpeg">
          {{ t(downloading ? 'notice.downloading' : found ? 'state.downloadAgain' : 'state.download') }}
        </button>
      </dd>
    </dl>
  </div>
  <ServerCard />
</template>

<script setup lang="ts">
import { computed } from 'vue'
import ServerCard from './ServerCard.vue'
import AppIcon from '../ui/AppIcon.vue'
import { isKey, t } from '../../i18n'
import { toolVersion, uptime } from '../../lib/format'
import { useActions } from '../../composables/useActions'
import { useStream } from '../../composables/useEventStream'

const {
  serviceStatus, serviceRunning, linkState, health, uptimeMs, watchfolder, toolchain, toolchainKnown, downloading,
} = useStream()
const { serviceBusy, start, askStop, askRestart, downloadFfmpeg } = useActions()

const found = computed(() => toolchain.value.ffmpeg_found && toolchain.value.ffprobe_found)
const stopped = computed(() =>
  serviceStatus.value ? serviceStatus.value.state === 'stopped' : !serviceRunning.value,
)
/** Between the two there is nothing to press. */
const moving = computed(() => ['starting', 'stopping'].includes(serviceStatus.value?.state ?? ''))
const state = computed(() => {
  const key = `service.${serviceStatus.value?.state ?? (serviceRunning.value ? 'running' : 'stopped')}`
  return isKey(key) ? t(key) : (serviceStatus.value?.state ?? '')
})
</script>

<style scoped>
dl {
  display: grid;
  grid-template-columns: max-content minmax(0, 1fr);
  gap: var(--space-2) var(--space-5);
  align-items: center;
  font-size: var(--fs-sm);
}
dt {
  color: var(--text-secondary);
}
dd {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
  min-height: var(--control-h-sm);
  overflow-wrap: anywhere;
}
</style>
