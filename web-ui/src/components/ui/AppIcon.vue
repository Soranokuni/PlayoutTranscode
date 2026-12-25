<template>
  <!-- The markup comes from the fixed list in `aether/icons.ts`, never from data. -->
  <svg
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    :stroke-width="size < 16 ? 2.25 : 2"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    focusable="false"
    v-html="ICONS[name]"
  />
</template>

<script setup lang="ts">
import { ICONS, type IconName } from '../../aether/icons'

withDefaults(defineProps<{ name: IconName; size?: number }>(), { size: 16 })
</script>

<style scoped>
svg {
  flex: none;
}
</style>
