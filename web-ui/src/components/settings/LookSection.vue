<template>
  <div class="card">
    <h2>{{ t('look.head') }}</h2>
    <div class="pair">
      <span>{{ t('look.lang') }}</span>
      <SegControl :model-value="lang" :label="t('look.lang')" :options="LANGS" @update:model-value="setLang" />
      <span>{{ t('look.theme') }}</span>
      <SegControl :model-value="themeChoice" :label="t('look.theme')" :options="themes" @update:model-value="setTheme" />
    </div>
    <p class="hint">{{ t('look.here') }}</p>
  </div>
  <div class="card">
    <h2>{{ t('look.home') }}</h2>
    <label v-for="c in CARDS" :key="c" class="switch">
      <span>{{ t(`card.${c}`) }}</span>
      <input type="checkbox" role="switch" :checked="cards[c]" @change="showCard(c, ($event.target as HTMLInputElement).checked)" />
      <i aria-hidden="true" />
    </label>
    <p class="hint">{{ t('look.homeHint') }}</p>
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import SegControl from '../ui/SegControl.vue'
import { lang, setLang, t, type Lang } from '../../i18n'
import { CARDS, cards, showCard } from '../../lib/homeCards'
import { setTheme, themeChoice } from '../../lib/theme'

/** Each in its own language, for whoever cannot read the other. */
const LANGS: { value: Lang; label: string }[] = [
  { value: 'el', label: 'Ελληνικά' },
  { value: 'en', label: 'English' },
]
const themes = computed(() =>
  (['dark', 'light', 'system'] as const).map((value) => ({ value, label: t(`look.${value}`) })),
)
</script>

<style scoped>
.pair {
  display: grid;
  grid-template-columns: max-content max-content;
  gap: var(--space-3) var(--space-5);
  align-items: center;
  margin-bottom: var(--space-3);
  font-size: var(--fs-sm);
}
</style>
