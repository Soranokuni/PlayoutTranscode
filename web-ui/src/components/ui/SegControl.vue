<template>
  <div class="seg" role="group" :aria-label="label">
    <button
      v-for="o in options"
      :key="o.value"
      type="button"
      :class="{ 'is-active': o.value === modelValue }"
      :aria-pressed="o.value === modelValue"
      @click="$emit('update:modelValue', o.value)"
    >
      {{ o.label }}<em v-if="o.count !== undefined">{{ o.count }}</em>
    </button>
  </div>
</template>

<script setup lang="ts" generic="T extends string">
defineProps<{
  modelValue: T
  options: { value: T; label: string; count?: number }[]
  label: string
}>()
defineEmits<{ 'update:modelValue': [value: T] }>()
</script>
