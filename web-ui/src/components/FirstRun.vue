<template>
  <form class="first" @submit.prevent="saveAndStart">
    <h2>{{ t('first.title') }}</h2>
    <p class="muted">{{ t('first.intro') }}</p>
    <div class="card">
      <h2>{{ t('first.paths') }}</h2>
      <PathFields />
    </div>
    <div class="card">
      <h2>{{ t('first.quality') }}</h2>
      <CrfFields :min="18" />
      <p class="hint">{{ t('first.qualityHint') }}</p>
    </div>
    <p v-if="saveError" class="field-error" role="alert">{{ saveError }}</p>
    <button class="btn btn--primary" :disabled="saving || serviceBusy">
      {{ t(saving ? 'settings.saving' : 'first.go') }}
    </button>
  </form>
</template>

<script setup lang="ts">
import CrfFields from './settings/CrfFields.vue'
import PathFields from './settings/PathFields.vue'
import { t } from '../i18n'
import { useActions } from '../composables/useActions'
import { useConfigForm } from '../composables/useConfigForm'

const emit = defineEmits<{ done: [] }>()
const { save, saving, saveError } = useConfigForm()
const { start, serviceBusy } = useActions()

async function saveAndStart() {
  if (!(await save())) return
  emit('done')
  await start()
}
</script>

<style scoped>
.first {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--space-4);
  width: min(760px, 100%);
  margin: var(--space-6) auto;
}
.card {
  width: 100%;
}
.card :deep(.grid) {
  display: grid;
  gap: var(--space-3);
}
.card .hint {
  margin-top: var(--space-2);
}
</style>
