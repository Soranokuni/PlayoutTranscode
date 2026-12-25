<template>
  <!--
    The service requires `X-Confirm-Destructive: yes` on stop, purge and
    retry-all precisely so that a client asks the operator first.
  -->
  <Teleport to="body">
    <div v-if="open" class="scrim" @click.self="$emit('cancel')">
      <div
        ref="panelRef"
        class="dialog"
        role="alertdialog"
        aria-modal="true"
        :aria-labelledby="titleId"
        :aria-describedby="bodyId"
      >
        <h2 :id="titleId">{{ title }}</h2>
        <p :id="bodyId">{{ body }}</p>
        <p v-if="detail" class="detail">{{ detail }}</p>
        <!-- For the choice that belongs *inside* the decision, not before it:
             whether a permanent delete also bins the media file. -->
        <div v-if="$slots.extra" class="extra">
          <slot name="extra" />
        </div>
        <div class="dialog-foot">
          <button ref="cancelRef" class="btn" @click="$emit('cancel')">{{ t('common.cancel') }}</button>
          <button class="btn btn--danger" :disabled="busy" @click="$emit('confirm')">
            {{ busy ? t('common.working') : confirmLabel }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
import { nextTick, onUnmounted, ref, useId, watch } from 'vue'
import { t } from '../i18n'
import { keepFocusInside, placeOf, type Place } from '../lib/focus'

const props = defineProps<{
  open: boolean
  title: string
  body: string
  /** Second line, for the consequence an operator may not have in mind. */
  detail?: string
  confirmLabel: string
  busy?: boolean
}>()

const emit = defineEmits<{
  confirm: []
  cancel: []
}>()

const titleId = useId()
const bodyId = useId()
const cancelRef = ref<HTMLButtonElement | null>(null)
const panelRef = ref<HTMLElement | null>(null)
let opener: Place | null = null

/**
 * Esc and Tab are handled at the document, not on the panel: the panel-level
 * `@keydown.esc` only fired while focus was inside it, so a click on the
 * backdrop's edge left Esc dead, and Tab walked straight out of the "modal"
 * into the page behind it.
 */
function onKeydown(e: KeyboardEvent) {
  if (!props.open) return
  if (e.key === 'Escape') {
    e.preventDefault()
    emit('cancel')
    return
  }
  if (panelRef.value) keepFocusInside(e, panelRef.value)
}

// Focus lands on Cancel, never on the destructive button: a stray Return must
// not be the thing that stops a bulk ingest. On close it goes back to the
// control that opened the dialog, or to the row after the one that is gone.
watch(
  () => props.open,
  async (open) => {
    if (open) {
      opener = placeOf(document.activeElement)
      document.addEventListener('keydown', onKeydown)
      await nextTick()
      cancelRef.value?.focus()
    } else {
      document.removeEventListener('keydown', onKeydown)
      const back = opener
      opener = null
      await nextTick()
      back?.restore()
    }
  },
  { immediate: true },
)

onUnmounted(() => document.removeEventListener('keydown', onKeydown))
</script>

<style scoped>
.detail {
  margin-top: var(--space-2);
}
.extra {
  margin-top: var(--space-4);
  padding: var(--space-3);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  background: var(--surface-inset);
}
</style>
