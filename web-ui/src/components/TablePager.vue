<template>
  <div class="pager">
    <span class="muted small num">{{ t('db.range', { from, to, all: total }) }}</span>
    <label class="push muted small" :for="id">{{ t('db.rows') }}</label>
    <select :id="id" v-model.number="limit" class="select">
      <option v-for="n in [15, 25, 50, 100]" :key="n" :value="n">{{ n }}</option>
    </select>
    <button class="btn btn--sm" :disabled="from <= 1" @click="$emit('step', -1)">{{ t('db.prev') }}</button>
    <button class="btn btn--sm" :disabled="to >= total" @click="$emit('step', 1)">{{ t('db.next') }}</button>
  </div>
</template>

<script setup lang="ts">
import { useId } from 'vue'
import { t } from '../i18n'

defineProps<{ from: number; to: number; total: number }>()
defineEmits<{ step: [by: 1 | -1] }>()
const limit = defineModel<number>('limit', { required: true })
const id = useId()
</script>

<style scoped>
.pager {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding-top: var(--space-3);
}
.select {
  width: auto;
  height: var(--control-h-sm);
}
</style>
