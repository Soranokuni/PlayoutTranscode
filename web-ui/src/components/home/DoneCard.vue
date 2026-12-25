<template>
  <section class="card" :aria-label="t('home.done')">
    <h2>{{ t('home.done') }}</h2>
    <p v-if="!done.length" class="muted small">{{ t('home.noDone') }}</p>
    <div v-else class="clips">
      <button v-for="a in done" :key="a.uuid" type="button" :title="a.display_name" @click="go('library', `all/${a.uuid}`)">
        <MediaImage :path="a.analysis?.thumb" />
        <b class="cut">{{ a.display_name || a.uuid.slice(0, 8) }}</b>
        <span class="muted num">{{ clock(a.duration_ms) }}</span>
      </button>
    </div>
  </section>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import MediaImage from '../ui/MediaImage.vue'
import { t } from '../../i18n'
import { clock } from '../../lib/format'
import { go } from '../../lib/route'
import { useJobLists } from '../../composables/useJobLists'
import { useStream, type AssetRecord } from '../../composables/useEventStream'

const SHOWN = 6
const { assets } = useStream()
const { finished } = useJobLists()

const done = computed(() => {
  const ready = new Map(assets.value.filter((a) => a.status === 'ready').map((a) => [a.uuid, a]))
  const out: AssetRecord[] = []
  for (const job of finished.value) {
    const a = job.phase === 'skipped' || !job.uuid ? undefined : ready.get(job.uuid)
    if (a) out.push(a)
    if (out.length === SHOWN) break
  }
  return out
})
</script>

<style scoped>
.clips {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(118px, 1fr));
  gap: var(--space-2) var(--space-3);
}
button {
  min-width: 0;
  padding: 0;
  border: 0;
  border-radius: var(--radius-md);
  background: none;
  font-size: var(--fs-xs);
  line-height: 1.35;
  text-align: left;
  cursor: pointer;
}
button :deep(.pic) {
  margin-bottom: var(--space-1);
}
b {
  display: block;
  font-weight: var(--fw-medium);
}
</style>
