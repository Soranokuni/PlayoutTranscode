<template>
  <label class="check">
    <input v-model="value" type="checkbox" />
    <span>
      {{ label }}
      <small v-if="hint" class="hint">{{ hint }}</small>
    </span>
  </label>
</template>

<script setup lang="ts">
defineProps<{ label: string; hint?: string }>()
const value = defineModel<boolean>()
</script>

<style scoped>
.check {
  display: flex;
  align-items: flex-start;
  gap: var(--space-2);
  margin-top: var(--space-3);
  font-size: var(--fs-sm);
  cursor: pointer;
}
input {
  margin-top: 4px;
}
small {
  display: block;
}
</style>
