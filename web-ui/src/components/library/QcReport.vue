<template>
  <div class="qc">
    <article v-for="(f, i) in findings" :key="i" :class="['found', f.tone]">
      <b>{{ f.what }}</b>
      <p v-if="f.why">{{ f.why }}</p>
      <div v-if="f.fixes.length" class="fixes">
        <button v-for="x in f.fixes" :key="x.label" type="button" class="btn btn--sm" @click="x.run">{{ x.label }}</button>
      </div>
    </article>
    <p v-if="more" class="small muted">{{ t('report.more', { n: more }) }}</p>
    <p v-if="!findings.length" class="fine">
      <AppIcon :name="clip.qc_report ? 'check' : 'info'" :size="20" />
      {{ t(clip.qc_report ? 'report.fine' : 'report.none') }}
    </p>
    <LoudnessChart v-if="clip.analysis?.waveform" :key="clip.analysis.waveform" :clip="clip" @seek="$emit('seek', $event)" />
    <p v-for="f in notes" :key="f.code" class="small muted">{{ sayFinding(f).what }} {{ sayFinding(f).why }}</p>
    <p v-if="clip.qc_report && !clip.analysis?.black" class="small muted">{{ t('report.notLooked') }}</p>
  </div>
</template>

<script setup lang="ts">
/** What the check found, in plain words, with the button that helps. */
import { computed } from 'vue'
import AppIcon from '../ui/AppIcon.vue'
import LoudnessChart from './LoudnessChart.vue'
import { t } from '../../i18n'
import { sayFinding } from '../../lib/findings'
import { go } from '../../lib/route'
import { marksOf } from '../../lib/spans'
import type { AssetRecord, Finding } from '../../composables/useEventStream'

const props = defineProps<{ clip: AssetRecord; canTrim: boolean }>()
const emit = defineEmits<{ seek: [ms: number]; trim: [from: number, to: number] }>()

interface Said {
  tone: 'bad' | 'warn'
  what: string
  why: string
  fixes: { label: string; run: () => void }[]
}
const MARKS_SHOWN = 6
/** Shorter ones are cuts and breaths, and fill the list for nothing. */
const LONG_ENOUGH = { black: 1000, silence: 3000, freeze: 3000 }

const all = computed<Finding[]>(
  () => props.clip.qc_report?.findings ?? (props.clip.warnings ?? []).map((code) => ({ code, message: code, severity: 'warning' })),
)
const notes = computed(() => all.value.filter((f) => f.severity === 'info'))
const marks = computed(() =>
  marksOf(props.clip).filter((m) => m.to - m.from >= LONG_ENOUGH[m.kind] || (m.kind === 'black' && (m.from === 0 || m.to >= props.clip.duration_ms))),
)
const more = computed(() => Math.max(0, marks.value.length - MARKS_SHOWN))

const findings = computed<Said[]>(() => {
  const checked = all.value
    .filter((f) => f.severity !== 'info')
    .map((f): Said => ({
      tone: f.severity === 'error' ? 'bad' : 'warn',
      ...sayFinding(f),
      fixes: /loudness_off|true_peak/.test(f.code) ? [{ label: t('fix.loudness'), run: () => go('settings', 'quality') }] : [],
    }))
  const a = props.clip.analysis
  const seen = marks.value.slice(0, MARKS_SHOWN).map((m): Said => {
    const atEdge = m.from === 0 || m.to >= props.clip.duration_ms
    const cut = atEdge && m.kind !== 'freeze' && props.canTrim && a?.suggested_in_ms !== undefined && a.suggested_out_ms !== undefined
    return {
      tone: 'warn',
      what: m.label,
      why: t(m.kind === 'black' && atEdge ? 'mark.blackEdge' : `mark.${m.kind}.hint`),
      fixes: [
        { label: t('report.goThere'), run: () => emit('seek', m.from) },
        ...(cut ? [{ label: t('report.cut'), run: () => emit('trim', a.suggested_in_ms!, a.suggested_out_ms!) }] : []),
      ],
    }
  })
  return [...checked, ...seen]
})
</script>

<style scoped>
.qc {
  display: grid;
  gap: var(--space-2);
}
.found {
  padding: var(--space-3);
  border: 1px solid color-mix(in srgb, var(--tone) 40%, transparent);
  border-left-width: 4px;
  border-radius: var(--radius-lg);
  background: color-mix(in srgb, var(--tone) 8%, transparent);
  font-size: var(--fs-sm);
  overflow-wrap: anywhere;
}
.found p {
  color: var(--text-secondary);
}
.bad {
  --tone: var(--status-error);
}
.warn {
  --tone: var(--status-warning);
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
  padding: var(--space-2) 0;
}
.fine svg {
  color: var(--status-ready);
}
</style>
