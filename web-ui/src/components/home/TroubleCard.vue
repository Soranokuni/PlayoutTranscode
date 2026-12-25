<template>
  <section ref="root" class="card" :aria-label="t('home.trouble')">
    <h2>
      {{ t('home.trouble') }}<span :class="['count', { warn: troubles.length }]">{{ troubles.length }}</span>
    </h2>
    <p v-if="!troubles.length" class="fine"><AppIcon name="check" :size="20" />{{ t('home.allFine') }}</p>
    <article v-for="x in troubles.slice(0, shown)" :key="x.id" :class="x.tone" :data-row="x.id">
      <MediaImage v-if="x.thumb" :path="x.thumb" class="thumb" />
      <div>
        <h3>{{ x.what }}</h3>
        <p class="muted small name" :title="x.path">{{ x.name }}</p>
        <p v-if="x.why">{{ x.why }}</p>
        <p v-if="x.raw" class="muted small name">{{ x.raw }}</p>
        <div class="fixes">
          <button
            v-for="(f, i) in x.fixes"
            :key="f.label"
            :class="['btn btn--sm', i ? 'btn--ghost' : x.tone === 'bad' ? 'btn--primary' : '']"
            :disabled="busy.has(x.id)"
            :aria-label="`${f.label}: ${x.name}`"
            @click="run(x.id, f.run)"
          >
            {{ f.label }}
          </button>
        </div>
      </div>
    </article>
    <button v-if="troubles.length > shown" class="btn btn--sm" @click="showMore">
      {{ t('lib.more', { n: troubles.length - shown }) }}
    </button>
  </section>
</template>

<script setup lang="ts">
import { nextTick, ref } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import MediaImage from '../ui/MediaImage.vue'
import { t } from '../../i18n'
import { useBusy } from '../../composables/useBusy'
import { useKeptFocus } from '../../composables/useKeptFocus'
import { useTroubles } from '../../composables/useTroubles'

const STEP = window.innerHeight > 900 ? 5 : 3
const shown = ref(STEP)
const troubles = useTroubles()
const { busy, run } = useBusy()
const root = ref<HTMLElement | null>(null)
useKeptFocus(root)
/** Whoever pressed it goes on with the first of the new ones: the button
 *  itself may be gone. */
async function showMore() {
  const next = shown.value
  shown.value += STEP
  await nextTick()
  root.value?.querySelectorAll('article')[next]?.querySelector('button')?.focus()
}
</script>

<style scoped>
.count.warn {
  background: var(--status-warning);
  color: var(--text-on-warning);
}
article {
  display: flex;
  gap: var(--space-3);
  margin-bottom: var(--space-2);
  padding: var(--space-3);
  border-left: var(--border-accent-w) solid var(--tone);
  border-radius: var(--radius-lg);
  background: color-mix(in srgb, var(--tone) 9%, transparent);
  font-size: var(--fs-sm);
}
.bad { --tone: var(--status-error); }
.warn { --tone: var(--status-warning); }
article > div {
  flex: 1;
  min-width: 0;
}
h3 {
  font-size: var(--fs-md);
  line-height: 1.3;
  overflow-wrap: anywhere;
}
.name {
  overflow-wrap: anywhere;
}
.thumb {
  flex: none;
  width: 96px;
  height: 54px;
}
.fixes {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
  margin-top: var(--space-2);
}
.fine {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}
.fine svg {
  color: var(--status-ready);
}
@media (min-width: 1700px) {
  .thumb {
    width: 160px;
    height: 90px;
  }
}
</style>
