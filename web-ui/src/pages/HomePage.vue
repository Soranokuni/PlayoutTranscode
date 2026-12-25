<template>
  <div class="home">
    <RunningCard :class="['run', { alone: !cards.queue }]" />
    <TroubleCard class="bad" />
    <QueueCard v-if="cards.queue" class="que" />
    <!-- Whatever is on fills the row. -->
    <div v-if="cards.speed || cards.space || cards.done" class="below">
      <SpeedCard v-if="cards.speed" :overview="overview" :failed="failed" />
      <SpaceCard v-if="cards.space" :overview="overview" :failed="failed" />
      <DoneCard v-if="cards.done" :class="{ large: !cards.speed || !cards.space }" />
    </div>
  </div>
</template>

<script setup lang="ts">
import DoneCard from '../components/home/DoneCard.vue'
import QueueCard from '../components/home/QueueCard.vue'
import RunningCard from '../components/home/RunningCard.vue'
import SpaceCard from '../components/home/SpaceCard.vue'
import SpeedCard from '../components/home/SpeedCard.vue'
import TroubleCard from '../components/home/TroubleCard.vue'
import { useOverview } from '../composables/useOverview'
import { cards } from '../lib/homeCards'

const { overview, failed } = useOverview()
</script>

<style scoped>
.home {
  display: grid;
  grid-template-columns: repeat(12, minmax(0, 1fr));
  /* A long list of troubles stretches the queue, not what runs. */
  grid-template-rows: max-content 1fr;
  align-content: start;
  gap: var(--space-3);
}
.run,
.que {
  grid-column: span 7;
}
.run.alone {
  grid-row: 1 / span 2;
}
.bad {
  grid-column: 8 / -1;
  grid-row: 1 / span 2;
}
.below {
  grid-column: 1 / -1;
  display: flex;
  gap: var(--space-3);
}
.below > * {
  flex: 1 1 0;
  min-width: 0;
}
.below > .large {
  flex-grow: 2;
}
@media (max-width: 1000px) {
  .home {
    grid-template-rows: none;
  }
  .home > * {
    grid-column: 1 / -1;
    grid-row: auto;
  }
  .below {
    flex-direction: column;
  }
}
</style>
