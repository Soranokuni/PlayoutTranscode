<template>
  <article>
    <div class="top">
      <b class="cut" :title="job.input_path">{{ fileName(job.input_path) }}</b>
      <span class="muted">{{ phaseOf(job) }}</span>
    </div>
    <ProgressBar
      :label="fileName(job.input_path)"
      :percent="job.progress"
      :determinate="known"
      :speed="job.encode_speed"
      :duration-ms="job.duration_ms || (job.duration_secs || 0) * 1000"
      :current-time-ms="job.current_time_ms || 0"
      :film="known ? film : null"
      tall
    />
  </article>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import ProgressBar from '../ProgressBar.vue'
import { fileName } from '../../lib/format'
import { phaseOf } from '../../lib/jobs'
import { useMedia } from '../../composables/useMedia'
import type { JobRecord } from '../../composables/useEventStream'

const props = defineProps<{ job: JobRecord }>()
const known = computed(() => (props.job.duration_ms || 0) > 0 || props.job.duration_secs > 0 || props.job.source_frame_count > 0)
// Asked for once in the life of this row. No answer leaves the plain bar.
const film = useMedia(() => `/api/v2/jobs/${encodeURIComponent(props.job.id)}/film`, known)
</script>

<style scoped>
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
