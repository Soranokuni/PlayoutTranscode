<template>
  <div class="home">
    <QueuePanel />
    <LibraryPanel />
  </div>
</template>

<script setup lang="ts">
import LibraryPanel from '../components/LibraryPanel.vue'
import QueuePanel from '../components/QueuePanel.vue'
</script>

<style scoped>
.home {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--space-4);
}
</style>
