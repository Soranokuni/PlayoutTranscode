<template>
  <div class="field">
    <label class="field-label" :for="id">{{ label }}</label>
    <input :id="id" v-model="value" class="input" spellcheck="false" />
    <p v-if="hint" class="hint">{{ hint }}</p>
  </div>
</template>

<script setup lang="ts">
import { useId } from 'vue'

defineProps<{ label: string; hint?: string }>()
const value = defineModel<string>()
const id = useId()
</script>
