<template>
  <div class="card">
    <h2>{{ t('speed.head') }}</h2>
    <div class="grid">
      <SelectField v-model="form.performance" :label="t('speed.profile')" :hint="t('speed.profileHint')" :options="speeds" />
      <NumberField
        v-model="form.concurrency"
        :label="t('speed.concurrency')"
        :hint="t('speed.concurrencyHint')"
        :min="1"
        :max="16"
      />
      <NumberField v-model="form.cpu_cores" :label="t('speed.cores')" :hint="t('speed.coresHint')" :min="0" :max="128" />
      <NumberField v-model="form.threads" :label="t('speed.threads')" :hint="t('speed.threadsHint')" :min="0" :max="128" />
    </div>
    <p v-if="form.performance === 'full'" class="note warn-text" role="status">
      {{ t('speed.fullWarn') }} <b v-if="guard && !guard.heard">{{ t('speed.fullUnheard') }}</b>
    </p>
    <p class="note num">
      {{ load.text }}
      <b v-if="load.over" class="warn-text">{{ t('speed.over', { n: cores }) }}</b>
    </p>
  </div>

  <div class="card">
    <h2>{{ t('quality.picture') }}</h2>
    <CrfFields />
    <p class="hint">{{ t('quality.crfHint') }}</p>
    <div class="grid">
      <SelectField v-model="form.preset" :label="t('quality.preset')" :hint="t('quality.presetHint')" :options="same(PRESETS)" />
      <SelectField v-model="form.tune" :label="t('quality.tune')" :options="same(TUNES)" />
      <TextField v-model="form.hd_maxrate" :label="t('quality.hdMax')" />
      <TextField v-model="form.hd_bufsize" :label="t('quality.hdBuf')" />
      <TextField v-model="form.sd_maxrate" :label="t('quality.sdMax')" />
      <TextField v-model="form.sd_bufsize" :label="t('quality.sdBuf')" />
    </div>
  </div>

  <div class="card">
    <h2>{{ t('quality.sound') }}</h2>
    <div class="grid">
      <SelectField v-model="form.loudness" :label="t('quality.loudness')" :hint="t('quality.loudnessHint')" :options="modes" />
      <template v-if="target">
        <NumberField v-model="form.lufs" :label="t('quality.lufs')" :step="0.5" :placeholder="target.lufs" />
        <NumberField v-model="form.peak" :label="t('quality.peak')" :step="0.5" :placeholder="target.peak" />
        <NumberField v-model="form.lra" :label="t('quality.lra')" :step="0.5" placeholder="7.0" />
      </template>
      <SelectField v-model="form.audio_codec" :label="t('quality.codec')" :options="same(CODECS)" />
      <TextField v-model="form.audio_bitrate" :label="t('quality.bitrate')" />
    </div>
    <CheckField v-model="form.dual_mono" :label="t('quality.dualMono')" :hint="t('quality.dualMonoHint')" />
  </div>

  <div class="card">
    <h2>{{ t('extras.head') }}</h2>
    <div class="grid">
      <SelectField
        v-model="form.analysis"
        :label="t('extras.analysis')"
        :hint="t('extras.analysisHint')"
        :options="AUTO.map((value) => ({ value, label: t(`extras.analysis.${value}`) }))"
      />
      <SelectField
        v-model="form.previews"
        :label="t('extras.previews')"
        :hint="t('extras.previewsHint')"
        :options="AUTO.map((value) => ({ value, label: t(`extras.previews.${value}`) }))"
      />
    </div>
    <div v-if="old && (old.backlog || old.asked)" class="old" role="status">
      <p class="note">
        {{ t('extras.old', { n: old.backlog }) }} {{ t(old.waiting_for ? `extras.wait.${old.waiting_for}` : 'extras.oldRuns') }}
        <b v-if="mine" class="warn-text">{{ t('extras.oldDisk') }}</b>
      </p>
      <button v-if="mine" type="button" class="btn" :disabled="serviceBusy" @click="catchUp(!old.asked)">
        {{ t(old.asked ? 'common.stop' : 'common.start') }}
      </button>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import CheckField from '../ui/CheckField.vue'
import CrfFields from './CrfFields.vue'
import NumberField from '../ui/NumberField.vue'
import SelectField from '../ui/SelectField.vue'
import TextField from '../ui/TextField.vue'
import { t } from '../../i18n'
import { useActions } from '../../composables/useActions'
import { useConfigForm } from '../../composables/useConfigForm'
import { useStream } from '../../composables/useEventStream'

const PRESETS = ['ultrafast', 'veryfast', 'faster', 'fast', 'medium', 'slow', 'slower', 'veryslow']
const TUNES = ['film', 'grain', 'animation', 'none']
const CODECS = ['aac', 'pcm_s16le', 'libmp3lame']
const AUTO = ['auto', 'on', 'off'] as const
const MODES = ['ebu_r128', 'atsc_a85', 'passthrough_validate', 'analyze_only', 'legacy_v1_encode'] as const
const same = (names: string[]) => names.map((value) => ({ value, label: value }))

const { form, cores } = useConfigForm()
const { serviceStatus } = useStream()
const { serviceBusy, catchUp } = useActions()
const guard = computed(() => serviceStatus.value?.air_guard)
const old = computed(() => serviceStatus.value?.previews)
/** Nobody else says when it is a good time: no Aether has ever reported here. */
const mine = computed(() => guard.value?.on_air === null && (old.value?.asked || old.value?.waiting_for === 'start'))

const speeds = computed(() =>
  (['light', 'normal', 'full'] as const).map((value) => ({ value, label: t(`speed.${value}`) })),
)
const modes = computed(() => MODES.map((value) => ({ value, label: t(`quality.loudness.${value}`) })))
const target = computed(
  () =>
    ({ ebu_r128: { lufs: '-23.0', peak: '-1.0' }, atsc_a85: { lufs: '-24.0', peak: '-2.0' } })[
      form.value.loudness as string
    ],
)

/** The same sum as the service does, for the numbers being typed. */
const load = computed(() => {
  const { concurrency, threads, cpu_cores } = form.value
  const files = concurrency || 1
  const half = Math.max(1, Math.floor((cores.value || 4) / 2))
  const each = threads > 0 ? threads : Math.max(1, Math.floor((cpu_cores > 0 ? cpu_cores : half) / files))
  const total = each * files
  const budget =
    cpu_cores > 0
      ? t('speed.budgetCores', { n: cpu_cores })
      : cores.value
        ? t('speed.budgetAutoCores', { n: half })
        : t('speed.budgetAuto')
  return { text: t('speed.sum', { each, files, total, budget }), over: cores.value > 0 && total > cores.value }
})
</script>

<style scoped>
.note {
  margin-top: var(--space-3);
  font-size: var(--fs-sm);
}
.grid + .hint,
.hint + .grid {
  margin-top: var(--space-2);
}
.old {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}
.old .btn {
  margin: var(--space-3) 0 0 auto;
}
</style>
