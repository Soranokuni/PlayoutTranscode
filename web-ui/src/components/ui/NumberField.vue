<template>
  <div class="field">
    <label class="field-label" :for="id">{{ label }}</label>
    <input
      :id="id"
      v-model.number="value"
      class="input num"
      type="number"
      :min="min"
      :max="max"
      :step="step"
      :placeholder="placeholder"
    />
    <p v-if="hint" class="hint">{{ hint }}</p>
  </div>
</template>

<script setup lang="ts" generic="T extends number | '' | undefined">
import { useId } from 'vue'

defineProps<{
  label: string
  hint?: string
  min?: number
  max?: number
  step?: number
  placeholder?: string
}>()
const value = defineModel<T>()
const id = useId()
</script>
