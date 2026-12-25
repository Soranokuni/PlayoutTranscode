<template>
  <div ref="grid" class="grid" @keydown="onKey">
    <button
      v-for="c in visible"
      :key="c.uuid"
      type="button"
      :class="{ 'is-active': c.uuid === selected }"
      :aria-current="c.uuid === selected || undefined"
      :tabindex="c.uuid === stop ? 0 : -1"
      :data-clip="c.uuid"
      :title="clipName(c)"
      @focus="stop = c.uuid"
      @click="$emit('select', c.uuid)"
      @contextmenu.prevent="$emit('menu', c, $event)"
    >
      <span class="shot">
        <MediaImage :path="c.analysis?.thumb" />
        <em v-if="c.duration_ms > 0">{{ clock(c.trim_out_ms - c.trim_in_ms || c.duration_ms) }}</em>
        <u v-if="ageOf(c)" :style="ageStyle(c)">{{ ageOf(c) }}</u>
      </span>
      <b>{{ clipName(c) }}</b>
      <span class="below">
        <span class="cut">{{ typeLabel(c) }}</span>
        <span v-if="c.status !== 'ready'" :class="['chip', TONE[c.status]]">{{ statusOf(c) }}</span>
        <span v-else-if="worries(c)" class="warn-text" :title="t('lib.worries', { n: worries(c) })">
          <AppIcon name="alert" :size="12" />{{ worries(c) }}
        </span>
      </span>
    </button>
    <div v-if="visible.length < clips.length" ref="end" class="end">
      <button type="button" class="btn btn--sm" @click="shown += STEP">{{ t('lib.more', { n: clips.length - visible.length }) }}</button>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import MediaImage from '../ui/MediaImage.vue'
import { t } from '../../i18n'
import { ageOf, clipName, statusOf, TONE, typeOf, worries } from '../../lib/clips'
import { clock } from '../../lib/format'
import type { AssetRecord } from '../../composables/useEventStream'

const props = defineProps<{ clips: AssetRecord[]; selected?: string; /** Another list, not the same one changed. */ of: string }>()
defineEmits<{ select: [uuid: string]; menu: [clip: AssetRecord, e: MouseEvent] }>()

const typeLabel = (c: AssetRecord) => {
  const type = typeOf(c)
  return type ? t(`type.${type}`) : c.virtual_folder
}
const AGES = ['K', '8', '12', '16', '18']
function ageStyle(c: AssetRecord) {
  const age = ageOf(c).replace('+', '')
  if (!AGES.includes(age)) return undefined
  return { background: `var(--rating-${age.toLowerCase()})`, color: `var(--rating-${age.toLowerCase()}-fg)` }
}

/** Thousands of cards at once are slow. More come as the end comes near. */
const STEP = 120
const shown = ref(STEP)
watch(() => props.of, () => (shown.value = STEP))
const visible = computed(() => props.clips.slice(0, shown.value))

const grid = ref<HTMLElement | null>(null)
/** Opened by its address, it may be far down. */
onMounted(async () => {
  const at = props.clips.findIndex((c) => c.uuid === props.selected)
  if (at < 1) return
  shown.value = Math.max(STEP, at + 1)
  await nextTick()
  grid.value?.querySelector('.is-active')?.scrollIntoView({ block: 'nearest' })
})
const end = ref<HTMLElement | null>(null)
const eye = new IntersectionObserver((seen) => {
  if (seen[seen.length - 1]!.isIntersecting) shown.value += STEP
}, { rootMargin: '800px' })
// Watched anew each time: an end that stays in view says nothing by itself.
watch([end, shown], async () => {
  eye.disconnect()
  await nextTick()
  if (end.value) eye.observe(end.value)
})
onUnmounted(() => eye.disconnect())

/** One stop for Tab in the whole grid; the arrows go from card to card. */
const stop = ref('')
watch(
  () => [props.clips, props.selected] as const,
  () => {
    if (visible.value.some((c) => c.uuid === stop.value) && grid.value?.contains(document.activeElement)) return
    const at = visible.value.find((c) => c.uuid === props.selected) ?? visible.value[0]
    stop.value = at?.uuid ?? ''
  },
  { immediate: true },
)
function onKey(e: KeyboardEvent) {
  const cards = [...(grid.value?.querySelectorAll<HTMLElement>('[data-clip]') ?? [])]
  const at = cards.indexOf(document.activeElement as HTMLElement)
  if (at < 0) return
  const top = cards[0]!.offsetTop
  const across = Math.max(1, cards.findIndex((c) => c.offsetTop > top) < 0 ? cards.length : cards.findIndex((c) => c.offsetTop > top))
  const to: Record<string, number> = {
    ArrowLeft: at - 1, ArrowRight: at + 1, ArrowUp: at - across, ArrowDown: at + across, Home: 0, End: cards.length - 1,
  }
  const next = to[e.key]
  if (next === undefined) return
  e.preventDefault()
  cards[Math.min(cards.length - 1, Math.max(0, next))]?.focus()
}
</script>

<style scoped>
.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
  align-content: start;
  gap: var(--space-2);
}
.grid > button {
  min-width: 0;
  padding: 5px;
  border: 2px solid transparent;
  border-radius: var(--radius-lg);
  background: var(--surface-row);
  text-align: left;
  cursor: pointer;
  content-visibility: auto;
  contain-intrinsic-size: auto 164px;
}
.grid > button:hover {
  background: var(--bg-hover);
}
.grid > button.is-active {
  border-color: var(--accent-primary);
}
.shot {
  position: relative;
  display: block;
}
.shot em {
  position: absolute;
  right: 5px;
  bottom: 5px;
  padding: 3px 5px;
  border-radius: 3px;
  background: rgb(0 0 0 / 0.75);
  color: #fff;
  font: 500 11px / 1 var(--font-mono);
}
.shot u {
  position: absolute;
  top: 5px;
  left: 5px;
  padding: 0 5px;
  border-radius: 3px;
  background: rgb(0 0 0 / 0.75);
  color: #fff;
  font-size: 11px;
  font-weight: var(--fw-bold);
  line-height: 18px;
  text-decoration: none;
}
b {
  display: -webkit-box;
  height: 2.7em;
  margin: 6px 3px 3px;
  overflow: hidden;
  font-size: var(--fs-xs);
  font-weight: var(--fw-semibold);
  line-height: 1.35;
  overflow-wrap: anywhere;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
}
.below {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-1);
  height: 22px;
  margin: 0 3px;
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
.below > .warn-text {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}
.end {
  grid-column: 1 / -1;
  padding: var(--space-3);
  text-align: center;
}
</style>
