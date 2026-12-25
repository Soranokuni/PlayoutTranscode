<template>
  <div class="card">
    <h2>{{ t('folders.head') }}</h2>
    <PathFields />
  </div>

  <div class="card">
    <h2>{{ t('folders.rules') }}</h2>
    <p class="hint">{{ t('folders.rulesHint') }}</p>
    <div v-for="(f, i) in form.input_folders" :key="i" class="rule">
      <div class="path">
        <input
          v-model="f.path"
          class="input mono"
          spellcheck="false"
          placeholder="D:\media\spots"
          :aria-label="t('folders.pathOf', { n: i + 1 })"
        />
        <p v-if="missing.includes(f.path.trim())" class="warn-text small">{{ t('folders.unreachable') }}</p>
      </div>
      <select v-model="f.content_type" class="select" :aria-label="t('folders.typeOf', { n: i + 1 })">
        <option value="">{{ t('folders.anyType') }}</option>
        <option v-for="c in CONTENT_TYPES" :key="c" :value="c">{{ t(`type.${c}`) }}</option>
      </select>
      <input
        v-model="f.folder"
        class="input"
        :placeholder="t('folders.library')"
        :aria-label="t('folders.libraryOf', { n: i + 1 })"
      />
      <select v-model="f.priority" class="select" :aria-label="t('folders.orderOf', { n: i + 1 })">
        <option value="high">{{ t('folders.orderHigh') }}</option>
        <option value="normal">{{ t('folders.orderNormal') }}</option>
        <option value="low">{{ t('folders.orderLow') }}</option>
      </select>
      <button
        class="btn btn--icon"
        type="button"
        :aria-label="t('folders.remove', { n: i + 1 })"
        :title="t('folders.remove', { n: i + 1 })"
        @click="form.input_folders.splice(i, 1)"
      >
        <AppIcon name="trash" />
      </button>
    </div>
    <button class="btn add" type="button" @click="add"><AppIcon name="plus" />{{ t('folders.add') }}</button>
  </div>

  <div class="card">
    <h2>{{ t('files.head') }}</h2>
    <div class="grid">
      <NumberField v-model="form.poll_secs" :label="t('files.poll')" :min="1" :max="3600" />
      <NumberField v-model="form.settle_secs" :label="t('files.settle')" :min="1" :max="3600" />
      <NumberField v-model="form.stable_polls" :label="t('files.polls')" :hint="t('files.pollsHint')" :min="1" :max="20" />
      <NumberField v-model="form.max_attempts" :label="t('files.attempts')" :min="1" :max="10" />
      <NumberField v-model="form.retry_delay_ms" :label="t('files.delay')" :min="0" :max="60000" :step="500" />
    </div>
    <div class="grid more">
      <TextField v-model="form.include" :label="t('files.include')" :hint="t('files.includeHint')" />
      <TextField v-model="form.exclude" :label="t('files.exclude')" />
      <NumberField v-model="form.upload_max_gb" :label="t('files.uploadMax')" :min="1" :max="10000" />
    </div>
    <CheckField v-model="form.auto_retry" :label="t('files.autoRetry')" :hint="t('files.autoRetryHint')" />
    <CheckField v-model="form.clean_source" :label="t('files.clean')" :hint="t('files.cleanHint')" />
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import CheckField from '../ui/CheckField.vue'
import NumberField from '../ui/NumberField.vue'
import TextField from '../ui/TextField.vue'
import PathFields from './PathFields.vue'
import { t } from '../../i18n'
import { CONTENT_TYPES } from '../../lib/contentTypes'
import { useConfigForm } from '../../composables/useConfigForm'
import { useStream } from '../../composables/useEventStream'

const { form } = useConfigForm()
const { watchfolder } = useStream()
const missing = computed(() => watchfolder.value?.missing_folders ?? [])

function add() {
  form.value.input_folders.push({ path: '', content_type: '', folder: '', priority: 'normal' })
}
</script>

<style scoped>
.rule {
  display: grid;
  grid-template-columns: minmax(180px, 2fr) minmax(110px, 1fr) minmax(130px, 1fr) minmax(120px, 1fr) auto;
  gap: var(--space-2);
  align-items: start;
  margin-top: var(--space-2);
}
@media (max-width: 1200px) {
  .rule {
    grid-template-columns: 1fr 1fr 1fr auto;
    padding-bottom: var(--space-3);
    border-bottom: 1px solid var(--border-subtle);
  }
  .rule .path {
    grid-column: 1 / -1;
  }
}
.more {
  margin-top: var(--space-3);
}
.add {
  margin-top: var(--space-3);
}
</style>
