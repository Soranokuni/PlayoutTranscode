<template>
  <div class="field">
    <label class="field-label" :for="id">{{ label }}</label>
    <div class="line">
      <input :id="id" v-model="value" class="input" type="password" autocomplete="new-password" :placeholder="kept ? t('tell.kept') : ''" />
      <button v-if="kept" type="button" class="btn btn--sm btn--ghost" @click="$emit('forget')">{{ t('tell.forget') }}</button>
    </div>
    <p v-if="forgets" class="warn-text small" role="status">{{ t('tell.forgets') }}</p>
    <p v-else class="hint">{{ t('tell.where') }}</p>
  </div>
</template>

<script setup lang="ts">
/** Something the service keeps and never shows. */
import { useId } from 'vue'
import { t } from '../../i18n'

defineProps<{ label: string; kept: boolean; forgets: boolean }>()
defineEmits<{ forget: [] }>()
const value = defineModel<string>()
const id = useId()
</script>

<style scoped>
.line {
  display: flex;
  gap: var(--space-2);
}
.line .input {
  flex: 1;
  min-width: 0;
}
</style>
