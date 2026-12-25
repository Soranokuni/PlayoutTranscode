<template>
  <div class="field">
    <label class="field-label" :for="id">{{ label }}</label>
    <select :id="id" v-model="value" class="select">
      <!-- A value of config.toml that is not in the list is shown, not lost. -->
      <option v-if="value !== undefined && !options.some((o) => o.value === value)" :value="value">{{ value }}</option>
      <option v-for="o in options" :key="o.value" :value="o.value">{{ o.label }}</option>
    </select>
    <p v-if="hint" class="hint">{{ hint }}</p>
  </div>
</template>

<script setup lang="ts" generic="T extends string">
import { useId } from 'vue'

defineProps<{ label: string; hint?: string; options: { value: T; label: string }[] }>()
const value = defineModel<T>()
const id = useId()
</script>
