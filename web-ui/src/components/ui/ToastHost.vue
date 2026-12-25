<template>
  <div class="toasts" role="region" aria-live="polite" :aria-label="t('common.messages')">
    <div
      v-for="x in toasts"
      :key="x.id"
      :class="['toast', x.kind]"
      :role="x.kind === 'error' ? 'alert' : 'status'"
      @mouseenter="holdToast(x.id, true)"
      @mouseleave="holdToast(x.id, false)"
      @focusin="holdToast(x.id, true)"
      @focusout="holdToast(x.id, false)"
    >
      <AppIcon :name="ICON[x.kind]" :size="18" />
      <div>
        <b>{{ x.title }}</b>
        <p v-if="x.detail">{{ x.detail }}</p>
      </div>
      <button v-if="x.action" class="btn btn--sm" @click="act(x)">{{ x.action.label }}</button>
      <button class="btn btn--icon btn--sm" :aria-label="t('common.close')" @click="closeToast(x.id)">
        <AppIcon name="close" :size="14" />
      </button>
    </div>
  </div>
</template>

<script setup lang="ts">
import AppIcon from './AppIcon.vue'
import type { IconName } from '../../aether/icons'
import { t } from '../../i18n'
import { closeToast, holdToast, toasts, type Toast, type ToastKind } from '../../lib/toast'

const ICON: Record<ToastKind, IconName> = { success: 'check', info: 'info', warning: 'alert', error: 'error' }

function act(x: Toast) {
  closeToast(x.id)
  x.action?.run()
}
</script>

<style scoped>
.toasts {
  position: fixed;
  right: var(--space-4);
  /* Above the bar that saves the settings. */
  bottom: 64px;
  z-index: var(--z-toast);
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  width: min(400px, calc(100vw - 2 * var(--space-4)));
}
.toast {
  display: flex;
  align-items: flex-start;
  gap: var(--space-3);
  padding: var(--space-3);
  border: 1px solid var(--surface-popover-border);
  border-left: var(--border-accent-w) solid var(--tone);
  border-radius: var(--radius-lg);
  background: var(--surface-popover);
  box-shadow: var(--shadow-3);
  font-size: var(--fs-sm);
  animation: toast-in var(--dur-base) var(--ease-out);
}
.toast > svg {
  color: var(--tone);
  margin-top: 1px;
}
.toast > div {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
}
.toast p {
  color: var(--text-secondary);
  font-size: var(--fs-xs);
}
.success { --tone: var(--status-ready); }
.info { --tone: var(--accent-primary); }
.warning { --tone: var(--status-warning); }
.error { --tone: var(--status-error); }
@keyframes toast-in {
  from {
    opacity: 0;
    transform: translateY(8px);
  }
}
</style>
