<template>
  <div class="grid">
    <div class="field">
      <label class="field-label" :for="`${id}w`">{{ t('folders.watch') }}</label>
      <input :id="`${id}w`" v-model="form.watch_folder" class="input mono" spellcheck="false" placeholder="D:\media\incoming" />
      <p v-if="missing.includes(form.watch_folder.trim())" class="warn-text small">{{ t('folders.unreachable') }}</p>
      <p class="hint">{{ t('folders.watchHint') }}</p>
    </div>
    <div class="field">
      <label class="field-label" :for="`${id}t`">{{ t('folders.target') }}</label>
      <input :id="`${id}t`" v-model="form.target_folder" class="input mono" spellcheck="false" placeholder="D:\media\playout" />
      <p class="hint">{{ t('folders.targetHint') }}</p>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, useId } from 'vue'
import { t } from '../../i18n'
import { useConfigForm } from '../../composables/useConfigForm'
import { useStream } from '../../composables/useEventStream'

const id = useId()
const { form } = useConfigForm()
const { watchfolder } = useStream()
const missing = computed(() => watchfolder.value?.missing_folders ?? [])
</script>
