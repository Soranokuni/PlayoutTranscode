<template>
  <section class="card" :aria-label="t('home.running')">
    <h2>{{ t('home.running') }}<span class="count">{{ processing.length }}</span></h2>
    <p v-if="!processing.length" class="empty">{{ t(paused ? 'home.idlePaused' : 'home.idle') }}</p>
    <RunningJob v-for="job in processing" :key="job.id" :job="job" />
  </section>
</template>

<script setup lang="ts">
import RunningJob from './RunningJob.vue'
import { t } from '../../i18n'
import { useActions } from '../../composables/useActions'
import { useJobLists } from '../../composables/useJobLists'

const { processing } = useJobLists()
const { paused } = useActions()
</script>

<style scoped>
article + article {
  margin-top: var(--space-4);
}
</style>
