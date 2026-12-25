<template>
  <section class="card" :aria-label="t('home.running')">
    <h2>{{ t('home.running') }}<span class="count">{{ processing.length }}</span></h2>
    <p v-if="!processing.length" class="empty">{{ t(paused ? 'home.idlePaused' : 'home.idle') }}</p>
    <article v-for="job in processing" :key="job.id">
      <div class="top">
        <b class="cut" :title="job.input_path">{{ fileName(job.input_path) }}</b>
        <span class="muted">{{ phaseOf(job) }}</span>
      </div>
      <ProgressBar
        :label="fileName(job.input_path)"
        :percent="job.progress"
        :determinate="(job.duration_ms || 0) > 0 || job.duration_secs > 0 || job.source_frame_count > 0"
        :speed="job.encode_speed"
        :duration-ms="job.duration_ms || (job.duration_secs || 0) * 1000"
        :current-time-ms="job.current_time_ms || 0"
        tall
      />
    </article>
  </section>
</template>

<script setup lang="ts">
import ProgressBar from '../ProgressBar.vue'
import { t } from '../../i18n'
import { fileName } from '../../lib/format'
import { phaseOf } from '../../lib/jobs'
import { useActions } from '../../composables/useActions'
import { useJobLists } from '../../composables/useJobLists'

const { processing } = useJobLists()
const { paused } = useActions()
</script>

<style scoped>
article + article {
  margin-top: var(--space-4);
}
.top {
  display: flex;
  justify-content: space-between;
  gap: var(--space-3);
  margin-bottom: var(--space-1);
  font-size: var(--fs-sm);
}
.top span {
  white-space: nowrap;
}
</style>
