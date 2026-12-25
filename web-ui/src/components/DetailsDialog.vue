<template>
  <Teleport to="body">
    <div v-if="details" class="scrim" @click.self="$emit('close')">
      <div ref="panel" class="dialog" role="dialog" aria-modal="true" :aria-labelledby="id">
        <div class="head">
          <h2 :id="id">{{ details.title }}</h2>
          <button ref="closeButton" class="btn btn--icon" :aria-label="t('common.close')" @click="$emit('close')">
            <AppIcon name="close" />
          </button>
        </div>
        <dl>
          <template v-for="[name, value] in details.facts" :key="name">
            <dt>{{ name }}</dt>
            <dd>{{ value }}</dd>
          </template>
        </dl>
        <template v-for="[name, text] in details.blocks" :key="name">
          <h3>{{ name }}</h3>
          <pre tabindex="0">{{ text }}</pre>
        </template>
      </div>
    </div>
  </Teleport>
</template>

<script lang="ts">
export interface Details {
  title: string
  facts: [string, string][]
  blocks: [string, string][]
}
</script>

<script setup lang="ts">
import { nextTick, onUnmounted, ref, useId, watch } from 'vue'
import AppIcon from './ui/AppIcon.vue'
import { t } from '../i18n'
import { keepFocusInside } from '../lib/focus'

const props = defineProps<{ details: Details | null }>()
const emit = defineEmits<{ close: [] }>()
const id = useId()
const panel = ref<HTMLElement | null>(null)
const closeButton = ref<HTMLElement | null>(null)
let opener: HTMLElement | null = null

function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape') emit('close')
  else if (panel.value) keepFocusInside(e, panel.value)
}
watch(
  () => props.details !== null,
  async (open) => {
    if (open) {
      opener = document.activeElement as HTMLElement | null
      document.addEventListener('keydown', onKey)
      await nextTick()
      closeButton.value?.focus()
    } else {
      document.removeEventListener('keydown', onKey)
      opener?.focus()
    }
  },
)
onUnmounted(() => document.removeEventListener('keydown', onKey))
</script>

<style scoped>
.dialog {
  width: min(820px, 100%);
}
.head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--space-3);
}
dl {
  display: grid;
  grid-template-columns: max-content minmax(0, 1fr);
  gap: var(--space-2) var(--space-4);
  font-size: var(--fs-sm);
}
dt {
  color: var(--text-secondary);
}
dd {
  overflow-wrap: anywhere;
}
h3 {
  margin: var(--space-4) 0 var(--space-1);
  font-size: var(--fs-sm);
}
pre {
  max-height: 260px;
  padding: var(--space-3);
  overflow: auto;
  border-radius: var(--radius-lg);
  background: var(--surface-inset);
  font: var(--fs-xs) / 1.6 var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
