<template>
  <div class="test">
    <button type="button" class="btn btn--sm" :disabled="!!busy" @click="$emit('test')">
      {{ t(busy === channel ? 'tell.testing' : 'tell.test') }}
    </button>
    <span v-if="last" :class="['small', last.ok ? 'muted' : 'warn-text']">
      {{ last.ok ? t('tell.lastOk', { when: when(last.at) }) : t('tell.lastFailed', { when: when(last.at), why: why(last.error ?? '') }) }}
    </span>
  </div>
</template>

<script setup lang="ts">
import { t } from '../../i18n'
import { when } from '../../lib/format'
import type { Channel, NotificationSettings } from '../../composables/useNotifications'

defineProps<{ last?: NotificationSettings['last'][number]; busy: string; channel: Channel; why: (code: string) => string }>()
defineEmits<{ test: [] }>()
</script>

<style scoped>
.test {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin-top: var(--space-3);
}
</style>
