<template>
  <div class="grid">
    <div v-for="p in PROFILES" :key="p" class="field">
      <label class="field-label" :for="`${id}${p}`">{{ t(`quality.crf${UP[p]}`) }}</label>
      <div class="slide">
        <input :id="`${id}${p}`" v-model.number="form[`crf_${p}`]" type="range" :min="min" max="51" />
        <output class="num">{{ form[`crf_${p}`] }}</output>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { useId } from 'vue'
import { t } from '../../i18n'
import { useConfigForm } from '../../composables/useConfigForm'

withDefaults(defineProps<{ min?: number }>(), { min: 0 })
const PROFILES = ['a', 'b', 'c'] as const
const UP = { a: 'A', b: 'B', c: 'C' } as const
const id = useId()
const { form } = useConfigForm()
</script>

<style scoped>
.slide {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}
.slide input {
  flex: 1;
  min-width: 0;
}
output {
  width: 2ch;
  font-weight: var(--fw-bold);
}
</style>
