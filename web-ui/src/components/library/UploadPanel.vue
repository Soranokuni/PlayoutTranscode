<template>
  <section ref="root" class="card" :aria-label="t('upload.title')">
    <div class="card-head">
      <h2>{{ t('upload.title') }}</h2>
      <label class="small muted" :for="typeId">{{ t('upload.type') }}</label>
      <select :id="typeId" v-model="type" class="select">
        <option value="">{{ t('upload.byFolder') }}</option>
        <option v-for="c in CONTENT_TYPES" :key="c" :value="c">{{ t(`type.${c}`) }}</option>
      </select>
      <label class="small muted" :for="folderId">{{ t('lib.folder') }}</label>
      <select :id="folderId" v-model="folder" class="select">
        <option value="">{{ t('upload.byFolder') }}</option>
        <option v-for="f in folders" :key="f" :value="f">{{ f }}</option>
      </select>
      <button type="button" class="btn btn--primary btn--sm" @click="pick?.click()">{{ t('upload.pick') }}</button>
      <input ref="pick" class="sr" type="file" multiple tabindex="-1" aria-hidden="true" @change="onPick" />
      <button type="button" class="btn btn--icon btn--sm push" :aria-label="t('common.close')" :title="t('common.close')" @click="$emit('close')">
        <AppIcon name="close" :size="14" />
      </button>
    </div>
    <p v-if="!uploads.length" class="muted small">{{ t('upload.hint') }}</p>
    <ul v-else>
      <li v-for="u in uploads" :key="u.key" :data-row="u.key">
        <b class="cut" :title="u.name">{{ u.name }}</b>
        <div
          class="meter"
          role="progressbar"
          :aria-label="u.name"
          aria-valuemin="0"
          aria-valuemax="100"
          :aria-valuenow="percent(u)"
        >
          <i :style="{ width: `${percent(u)}%` }" />
        </div>
        <span :class="['num', 'say', { 'warn-text': u.why || u.state === 'lost' }]">{{ say(u) }}</span>
        <button v-if="['waiting', 'sending', 'retrying'].includes(u.state)" type="button" class="btn btn--ghost btn--sm" @click="pauseUpload(u.key)">
          {{ t('upload.pause') }}
        </button>
        <button v-else-if="u.state === 'paused'" type="button" class="btn btn--ghost btn--sm" @click="resumeUpload(u.key)">
          {{ t('upload.resume') }}
        </button>
        <button v-else-if="u.state === 'lost'" type="button" class="btn btn--sm" @click="pick?.click()">{{ t('upload.pickAgain') }}</button>
        <button v-else-if="u.asset" type="button" class="btn btn--ghost btn--sm" @click="$emit('open', u.asset)">{{ t('upload.see') }}</button>
        <button v-else-if="u.state === 'done'" type="button" class="btn btn--ghost btn--sm" @click="go('queue')">{{ t('upload.toQueue') }}</button>
        <span v-else />
        <button
          type="button"
          class="btn btn--icon btn--sm"
          :aria-label="t(over(u) ? 'upload.forget' : 'upload.cancel', { name: u.name })"
          :title="t(over(u) ? 'upload.forget' : 'upload.cancel', { name: u.name })"
          @click="dropUpload(u.key)"
        >
          <AppIcon name="close" :size="14" />
        </button>
      </li>
    </ul>
    <button v-if="uploads.some(over)" type="button" class="btn btn--ghost btn--sm" @click="clearUploads">{{ t('upload.clear') }}</button>
  </section>
</template>

<script setup lang="ts">
import { ref, useId } from 'vue'
import { useKeptFocus } from '../../composables/useKeptFocus'
import AppIcon from '../ui/AppIcon.vue'
import { t } from '../../i18n'
import { CONTENT_TYPES } from '../../lib/contentTypes'
import { bytes, clock } from '../../lib/format'
import { go } from '../../lib/route'
import {
  addUploads, clearUploads, dropUpload, pauseUpload, resumeUpload, uploads, type Upload,
  reason,
} from '../../composables/useUploads'

defineProps<{ folders: string[] }>()
defineEmits<{ close: []; open: [uuid: string] }>()

const root = ref<HTMLElement | null>(null)
useKeptFocus(root, true)

const typeId = useId()
const folderId = useId()
const type = ref('')
const folder = ref('')
const pick = ref<HTMLInputElement | null>(null)

const add = (files: Iterable<File>) => addUploads(files, { type: type.value, folder: folder.value })
function onPick() {
  if (pick.value?.files?.length) add([...pick.value.files])
  // So that the same file can be picked again.
  if (pick.value) pick.value.value = ''
}
defineExpose({ add })

const over = (u: Upload) => ['done', 'known', 'failed'].includes(u.state)
const percent = (u: Upload) => (u.size ? Math.floor((u.sent / u.size) * 100) : 0)

function say(u: Upload): string {
  switch (u.state) {
    case 'sending': {
      const left = u.speed ? clock(((u.size - u.sent) / u.speed) * 1000) : ''
      return [`${percent(u)}%`, u.speed && `${bytes(u.speed)}/s`, left && t('queue.left', { time: left })].filter(Boolean).join(' · ')
    }
    case 'failed':
      return u.why ? reason(u.why) : ''
    case 'paused':
      return u.why ? `${percent(u)}% · ${reason(u.why)}` : t('upload.state.paused')
    case 'lost':
      return t('upload.state.lost', { percent: percent(u) })
    default:
      return t(`upload.state.${u.state}`)
  }
}
</script>

<style scoped>
.select {
  width: auto;
  max-width: 220px;
}
ul {
  display: grid;
  grid-template-columns: minmax(120px, 1fr) minmax(80px, 160px) minmax(150px, 1.2fr) auto auto;
  gap: var(--space-1) var(--space-3);
  max-height: 168px;
  overflow: auto;
  list-style: none;
}
li {
  display: grid;
  grid-column: 1 / -1;
  grid-template-columns: subgrid;
  align-items: center;
  font-size: var(--fs-xs);
}
.meter {
  height: 6px;
  overflow: hidden;
  border-radius: var(--radius-pill);
  background: var(--border-medium);
}
.meter i {
  display: block;
  height: 100%;
  background: var(--accent-primary);
}
.say:not(.warn-text) {
  color: var(--text-secondary);
}
.sr {
  position: absolute;
  width: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
