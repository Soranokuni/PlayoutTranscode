<template>
  <LibraryPanel :show="part" />
</template>

<script setup lang="ts">
import LibraryPanel from '../components/LibraryPanel.vue'
import { part } from '../lib/route'
</script>
