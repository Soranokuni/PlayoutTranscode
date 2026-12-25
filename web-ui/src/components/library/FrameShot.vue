<template>
  <figure :class="['shot', tone]">
    <figcaption>{{ label }}</figcaption>
    <div v-if="none || picture === null" class="none">
      <AppIcon :name="tone === 'bad' ? 'alert' : 'film'" :size="20" />
      <span>{{ none || t('replace.noPicture') }}</span>
    </div>
    <img v-else-if="picture" :src="picture" alt="" />
    <time>{{ time }}</time>
  </figure>
</template>

<script setup lang="ts">
/** One frame of one of the two files, with its place in it. */
import { ref, watch } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import { t } from '../../i18n'
import type { Frames } from '../../lib/frames'

const props = defineProps<{
  label: string
  time: string
  frames: Frames | null
  ms: number
  /** Said in the place of a picture. */
  none?: string
  tone?: 'bad' | 'amb'
}>()

/** Empty while it is being fetched, null when there is none. */
const picture = ref<string | null>('')
let seq = 0
watch(
  () => [props.frames, props.none ? -1 : props.ms] as const,
  async ([frames, ms]) => {
    const mine = ++seq
    picture.value = ''
    if (!frames || ms < 0) return
    const found = await frames.at(ms)
    if (mine === seq) picture.value = found
  },
  { immediate: true },
)
</script>

<style scoped>
.shot {
  position: relative;
  overflow: hidden;
  aspect-ratio: 16 / 9;
  margin: 0;
  border: 2px solid var(--border-subtle);
  border-radius: var(--radius-md);
  background: #000;
}
.bad {
  border-color: var(--status-error);
}
.amb {
  border-color: var(--status-warning);
}
img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: contain;
}
figcaption,
time {
  position: absolute;
  z-index: 1;
  padding: 4px 6px;
  border-radius: 3px;
  background: rgb(0 0 0 / 0.78);
  color: #fff;
  font: 600 11px / 1 var(--font-ui);
}
figcaption {
  top: 5px;
  left: 5px;
}
time {
  right: 5px;
  bottom: 5px;
  font: 500 11px / 1 var(--font-mono);
}
.none {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 5px;
  height: 100%;
  padding: 18px 10px 14px;
  background: repeating-linear-gradient(45deg, #1a1d24 0 8px, #14171d 8px 16px);
  color: #e8ebf0;
  font-size: 12px;
  line-height: 1.35;
  text-align: center;
}
.bad .none :deep(svg) {
  color: #ff7a86;
}
</style>
