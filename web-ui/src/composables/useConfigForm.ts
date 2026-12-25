/** The settings as the operator edits them, apart from what the service has. */
import { computed, inject, ref, watch, type InjectionKey } from 'vue'
import { t } from '../i18n'
import { toast } from '../lib/toast'
import type { AudioPolicyPayload, ConfigPayload, EventStream } from './useEventStream'

export type ConfigForm = ReturnType<typeof createConfigForm>
export const configFormKey: InjectionKey<ConfigForm> = Symbol('config-form')

export function useConfigForm(): ConfigForm {
  const form = inject(configFormKey)
  if (!form) throw new Error('No settings form is provided')
  return form
}

type Auto = 'auto' | 'on' | 'off'

export function toForm(cfg: ConfigPayload | null) {
  const audio = cfg?.audio_policy
  const p = cfg?.profiles
  const inn = cfg?.ingestion
  return {
    watch_folder: cfg?.paths.watch_folder ?? '',
    target_folder: cfg?.paths.target_folder ?? '',
    input_folders: (cfg?.paths.input_folders ?? []).map((f) => ({
      path: f.path,
      content_type: f.content_type ?? '',
      folder: f.folder ?? '',
      priority: f.priority ?? ('normal' as 'low' | 'normal' | 'high'),
    })),
    preset: cfg?.encoding.preset ?? 'medium',
    tune: cfg?.encoding.tune || 'film',
    audio_codec: cfg?.encoding.audio_codec ?? 'aac',
    audio_bitrate: cfg?.encoding.audio_bitrate || '320k',
    cpu_cores: cfg?.encoding.cpu_cores ?? 0,
    threads: cfg?.encoding.ffmpeg_threads ?? 0,
    crf_a: p?.a.crf ?? 22,
    crf_b: p?.b.crf ?? 21,
    crf_c: p?.c.crf ?? 18,
    hd_maxrate: p?.a.maxrate || '20M',
    hd_bufsize: p?.a.bufsize || '30M',
    sd_maxrate: p?.c.maxrate || '8M',
    sd_bufsize: p?.c.bufsize || '12M',
    concurrency: inn?.max_concurrency ?? 2,
    poll_secs: inn?.poll_secs ?? 10,
    settle_secs: inn?.settle_secs ?? 5,
    stable_polls: inn?.stable_polls_min ?? 2,
    auto_retry: inn?.auto_retry_on_start ?? true,
    max_attempts: inn?.max_attempts ?? 2,
    retry_delay_ms: inn?.retry_delay_ms ?? 2000,
    clean_source: inn?.clean_source_after_success ?? false,
    loudness: audio?.mode || ('ebu_r128' as AudioPolicyPayload['mode']),
    lufs: audio?.target_lufs as number | '' | undefined,
    peak: audio?.true_peak_dbtp as number | '' | undefined,
    lra: audio?.lra_target as number | '' | undefined,
    dual_mono: !!audio?.dual_mono,
    performance: cfg?.performance?.profile ?? ('normal' as 'light' | 'normal' | 'full'),
    analysis: (cfg?.performance?.analysis ?? 'auto') as Auto,
    previews: (cfg?.performance?.previews ?? 'auto') as Auto,
  }
}
export type ConfigValues = ReturnType<typeof toForm>

/**
 * What `PUT /api/config` gets.
 *
 * The form shows a part of the configuration, and the rest must stay as it is.
 * So a profile that is off is not mentioned, and the audio policy, which the
 * service replaces as a whole, goes back as it was loaded with the edits on top.
 */
export function toPayload(form: ConfigValues, loaded: ConfigPayload | null, saved = toForm(loaded)) {
  const optional = (n: number | '' | undefined) => (typeof n === 'number' ? n : undefined)
  // One rate on the page for A and B. B is left alone unless it was edited, so
  // a B with its own rate in config.toml keeps it.
  const hdEdited =
    !loaded || form.hd_maxrate !== saved.hd_maxrate || form.hd_bufsize !== saved.hd_bufsize
  const hd = { maxrate: form.hd_maxrate, bufsize: form.hd_bufsize }
  return {
    paths: {
      watch_folder: form.watch_folder,
      target_folder: form.target_folder,
      input_folders: form.input_folders
        .filter((f) => f.path.trim())
        .map((f) => ({
          path: f.path.trim(),
          content_type: f.content_type || null,
          folder: f.folder.trim() || null,
          priority: f.priority === 'normal' ? null : f.priority,
        })),
    },
    encoding: {
      preset: form.preset,
      ffmpeg_threads: form.threads,
      cpu_cores: form.cpu_cores,
      audio_codec: form.audio_codec,
      audio_bitrate: form.audio_bitrate,
      tune: form.tune,
    },
    audio_policy: {
      sample_rate_hz: 48000,
      channels: 2,
      preserve_original: false,
      ...loaded?.audio_policy,
      mode: form.loudness,
      codec: form.audio_codec,
      bitrate: form.audio_bitrate,
      target_lufs: optional(form.lufs),
      true_peak_dbtp: optional(form.peak),
      lra_target: optional(form.lra),
      dual_mono: form.dual_mono,
    },
    profile_a: { crf: form.crf_a, ...hd },
    profile_b: hdEdited ? { crf: form.crf_b, ...hd } : { crf: form.crf_b },
    profile_c: { crf: form.crf_c, maxrate: form.sd_maxrate, bufsize: form.sd_bufsize },
    ingestion: {
      settle_secs: Number(form.settle_secs) || 5,
      poll_secs: Number(form.poll_secs) || 10,
      max_concurrency: form.concurrency,
      stable_polls_min: form.stable_polls,
      auto_retry_on_start: form.auto_retry,
      max_attempts: form.max_attempts,
      retry_delay_ms: form.retry_delay_ms,
      clean_source_after_success: form.clean_source,
    },
    performance: { profile: form.performance, analysis: form.analysis, previews: form.previews },
  }
}

export function createConfigForm(stream: Pick<EventStream, 'config' | 'fetchConfig' | 'putConfig'>) {
  const { config } = stream
  const form = ref<ConfigValues>(toForm(null))
  /** What the service has, as far as anybody here knows: read from it, or
   *  accepted by it when it could not be read afterwards. */
  const clean = ref(JSON.stringify(form.value))
  const saving = ref(false)
  const saveError = ref('')
  const dirty = computed(() => JSON.stringify(form.value) !== clean.value)
  const cores = computed(() => config.value?.system?.available_logical_cores ?? 0)

  function discard() {
    form.value = JSON.parse(clean.value)
    saveError.value = ''
  }

  // A refresh of the settings never overwrites what somebody is typing.
  watch(config, (cfg) => {
    if (!cfg) return
    const typing = dirty.value
    clean.value = JSON.stringify(toForm(cfg))
    if (!typing) discard()
  }, { immediate: true, flush: 'sync' })

  async function save(): Promise<boolean> {
    if (saving.value) return false
    saving.value = true
    saveError.value = ''
    const sent = JSON.stringify(form.value)
    const before = config.value
    try {
      await stream.putConfig(toPayload(form.value, config.value, JSON.parse(clean.value)) as unknown as Partial<ConfigPayload>)
      // Anything typed while it was on its way is still not saved. Otherwise
      // the form takes what the service made of it, if it could be read.
      if (config.value === before) clean.value = sent
      else if (JSON.stringify(form.value) === sent) discard()
      toast('success', t('settings.saved'))
      return true
    } catch (e) {
      saveError.value = t('settings.saveFailed', { why: e instanceof Error ? e.message : String(e) })
      return false
    } finally {
      saving.value = false
    }
  }

  return { form, dirty, saving, saveError, cores, save, discard }
}
