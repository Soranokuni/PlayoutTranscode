<template>
  <section class="card" :aria-label="t('queue.title')">
    <h2>
      {{ t('queue.title') }}<span class="count">{{ queued.length }}</span>
      <button class="btn btn--ghost btn--sm push" @click="go('queue')">{{ t('home.wholeQueue') }}</button>
    </h2>
    <p v-if="!queued.length" class="muted small">{{ t('home.noQueue') }}</p>
    <ol v-else>
      <li v-for="(job, i) in queued.slice(0, 20)" :key="job.id">
        <span class="muted num">{{ i + 1 }}</span>
        <b class="cut" :title="job.input_path">{{ fileName(job.input_path) }}</b>
        <span class="muted small cut">{{ waitsFor(job, paused) }}</span>
      </li>
    </ol>
  </section>
</template>

<script setup lang="ts">
import { t } from '../../i18n'
import { fileName } from '../../lib/format'
import { waitsFor } from '../../lib/jobs'
import { go } from '../../lib/route'
import { useActions } from '../../composables/useActions'
import { useJobLists } from '../../composables/useJobLists'

const { queued } = useJobLists()
const { paused } = useActions()
</script>

<style scoped>
/* As many as fit: what does not wraps into a column nobody sees. */
section {
  display: flex;
  flex-direction: column;
}
ol {
  display: flex;
  flex: 1 1 var(--rows);
  flex-flow: column wrap;
  height: var(--rows);
  min-height: var(--rows);
  overflow: hidden;
  list-style: none;
  --rows: 128px;
}
@media (min-height: 900px) {
  ol {
    --rows: 192px;
  }
}
li {
  display: flex;
  flex: none;
  width: 100%;
  align-items: center;
  gap: var(--space-3);
  height: 32px;
  border-top: 1px solid var(--border-subtle);
  font-size: var(--fs-sm);
}
li > .num {
  width: 16px;
  flex: none;
}
b {
  flex: 1;
  font-weight: var(--fw-medium);
}
</style>
