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
          <button class="btn btn--danger" :disabled="busy || blocked" @click="$emit('confirm')">
            {{ busy ? t('common.working') : confirmLabel }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
import { ref, useId } from 'vue'
import { useModal } from '../composables/useModal'
import { t } from '../i18n'

const props = defineProps<{
  open: boolean
  title: string
  body: string
  /** Second line, for the consequence an operator may not have in mind. */
  detail?: string
  confirmLabel: string
  busy?: boolean
  /** Something in `extra` has to be answered first. */
  blocked?: boolean
}>()

const emit = defineEmits<{
  confirm: []
  cancel: []
}>()

const titleId = useId()
const bodyId = useId()
const cancelRef = ref<HTMLButtonElement | null>(null)
const panelRef = ref<HTMLElement | null>(null)
useModal(() => props.open, panelRef, () => cancelRef.value, () => emit('cancel'))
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
