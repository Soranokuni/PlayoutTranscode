<template>
  <span ref="root" class="pic" aria-hidden="true">
    <img v-if="url" :src="url" alt="" decoding="async" />
    <AppIcon v-else name="film" :size="20" />
  </span>
</template>

<script setup lang="ts">
/** A picture of the service. Decorative: the name always stands next to it. */
import { onMounted, onUnmounted, ref } from 'vue'
import AppIcon from './AppIcon.vue'
import { useMedia } from '../../composables/useMedia'

const props = defineProps<{ path?: string | null }>()
const root = ref<HTMLElement | null>(null)
const near = ref(false)
const url = useMedia(() => props.path, near)

let eye: IntersectionObserver | null = null
onMounted(() => {
  eye = new IntersectionObserver((seen) => (near.value = seen[seen.length - 1]!.isIntersecting), { rootMargin: '300px' })
  if (root.value) eye.observe(root.value)
})
onUnmounted(() => eye?.disconnect())
</script>

<style scoped>
.pic {
  display: grid;
  place-items: center;
  overflow: hidden;
  aspect-ratio: 16 / 9;
  border-radius: var(--radius-md);
  background: var(--surface-inset);
  color: var(--text-muted);
}
img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
}
</style>
