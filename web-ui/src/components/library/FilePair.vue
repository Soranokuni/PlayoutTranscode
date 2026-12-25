<template>
  <div class="files">
    <div>
      <span>{{ t('replace.now') }}</span>
      <b class="cut" :title="before.name">{{ before.name }}</b>
      <em class="num">{{ before.says }}<template v-if="before.missing"> · <strong class="bad-text">{{ t('replace.missing') }}</strong></template></em>
    </div>
    <AppIcon name="chevron-right" :size="20" />
    <div class="after">
      <span>{{ t('replace.after') }}</span>
      <b class="cut" :title="after.name">{{ after.name }}</b>
      <em class="num">{{ after.says }}</em>
    </div>
    <slot />
  </div>
</template>

<script setup lang="ts">
import AppIcon from '../ui/AppIcon.vue'
import { t } from '../../i18n'

interface Side {
  name: string
  says: string
  missing?: boolean
}
defineProps<{ before: Side; after: Side }>()
</script>

<style scoped>
.files {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}
.files > svg {
  flex: none;
  color: var(--text-muted);
}
.files > div {
  flex: 1;
  min-width: 0;
  padding: 8px 12px;
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  background: var(--surface-inset);
}
.files > .after {
  border-color: var(--accent-primary);
}
span,
em {
  color: var(--text-secondary);
  font-size: var(--fs-xs);
  font-style: normal;
}
b {
  display: block;
  margin: 2px 0;
}
.bad-text {
  color: var(--status-error);
}
@media (max-width: 700px) {
  .files {
    flex-wrap: wrap;
  }
}
</style>
