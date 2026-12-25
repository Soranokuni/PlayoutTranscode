<template>
  <Teleport to="body">
    <div v-if="at" class="cover" @pointerdown.self="close" @contextmenu.prevent="close">
      <div ref="menu" class="menu" role="menu" :aria-label="clipName(at.clip)" :style="{ left: `${place.x}px`, top: `${place.y}px` }">
        <button v-if="replaceable" type="button" role="menuitem" @click="choose('replace')">
          <AppIcon name="refresh" :size="14" />{{ t('replace.start') }}
        </button>
        <hr v-if="replaceable" />
        <button type="button" role="menuitem" @click="choose('trash')"><AppIcon name="trash" :size="14" />{{ t('lib.remove') }}</button>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
/** What a right click on a card offers, or the menu key on it. */
import { nextTick, onUnmounted, reactive, ref, shallowRef } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import { t } from '../../i18n'
import { clipName } from '../../lib/clips'
import type { AssetRecord } from '../../composables/useEventStream'

const emit = defineEmits<{ replace: [clip: AssetRecord]; trash: [clip: AssetRecord] }>()
const at = shallowRef<{ clip: AssetRecord; from: HTMLElement } | null>(null)
const replaceable = ref(false)
const place = reactive({ x: 0, y: 0 })
const menu = ref<HTMLElement | null>(null)

async function open(clip: AssetRecord, e: MouseEvent, canReplace: boolean) {
  const from = e.currentTarget as HTMLElement
  const box = from.getBoundingClientRect()
  // The menu key gives no place of its own in some browsers.
  const byKey = !e.clientX && !e.clientY
  Object.assign(place, byKey ? { x: box.left + 8, y: box.top + 8 } : { x: e.clientX, y: e.clientY })
  replaceable.value = canReplace
  at.value = { clip, from }
  document.addEventListener('keydown', onKey, true)
  await nextTick()
  const size = menu.value?.getBoundingClientRect()
  if (size) {
    place.x = Math.max(4, Math.min(place.x, innerWidth - size.width - 4))
    place.y = Math.max(4, Math.min(place.y, innerHeight - size.height - 4))
  }
  items()[0]?.focus()
}
const items = () => [...(menu.value?.querySelectorAll<HTMLElement>('[role=menuitem]') ?? [])]

function onKey(e: KeyboardEvent) {
  const all = items()
  const now = all.indexOf(document.activeElement as HTMLElement)
  if (e.key === 'ArrowDown') all[(now + 1) % all.length]?.focus()
  else if (e.key === 'ArrowUp') all[(now - 1 + all.length) % all.length]?.focus()
  else if (e.key === 'Escape' || e.key === 'Tab') close()
  else return
  e.preventDefault()
  e.stopPropagation()
}
function close() {
  document.removeEventListener('keydown', onKey, true)
  const from = at.value?.from
  at.value = null
  from?.focus({ preventScroll: true })
}
onUnmounted(() => document.removeEventListener('keydown', onKey, true))
function choose(what: 'replace' | 'trash') {
  const clip = at.value!.clip
  // The card has the focus again, so that a dialog gives it back there.
  close()
  if (what === 'replace') emit('replace', clip)
  else emit('trash', clip)
}
defineExpose({ open })
</script>

<style scoped>
.cover {
  position: fixed;
  z-index: var(--z-context-menu);
  inset: 0;
}
.menu {
  position: absolute;
  min-width: 200px;
  padding: 4px;
  border: 1px solid var(--surface-popover-border);
  border-radius: var(--radius-lg);
  background: var(--surface-popover);
  box-shadow: var(--shadow-3);
}
button {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  width: 100%;
  padding: 7px 10px;
  border: 0;
  border-radius: var(--radius-md);
  background: none;
  font-size: var(--fs-sm);
  text-align: left;
  cursor: pointer;
}
button:is(:hover, :focus-visible) {
  background: var(--bg-hover);
}
hr {
  margin: 4px 0;
  border: 0;
  border-top: 1px solid var(--border-subtle);
}
</style>
