/** The settings as the operator edits them, apart from what the service has. */
import { computed, inject, ref, watch, type InjectionKey } from 'vue'
import { isKey, t } from '../i18n'
import { isLoopback } from '../lib/address'
import { toast } from '../lib/toast'
import { ConfigRefused, type AudioPolicyPayload, type ConfigPayload, type EventStream } from './useEventStream'

export type ConfigForm = ReturnType<typeof createConfigForm>
export const configFormKey: InjectionKey<ConfigForm> = Symbol('config-form')

export function useConfigForm(): ConfigForm {
  const form = inject(configFormKey)
  if (!form) throw new Error('No settings form is provided')
  return form
}

type Auto = 'auto' | 'on' | 'off'

/** Lists are typed as text, one on each line or with commas. */
const listed = (text: string) => text.split(/[\s,;]+/).filter(Boolean)
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b)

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
    include: (inn?.include_extensions ?? []).join(', '),
    exclude: (inn?.exclude_extensions ?? []).join(', '),
    upload_max_gb: inn?.upload_max_gb as number | '' | undefined,
    web_port: cfg?.server?.web_port ?? 4353,
    bind_address: cfg?.server?.bind_address ?? '127.0.0.1',
    allowed_hosts: (cfg?.server?.allowed_hosts ?? []).join('\n'),
    allowed_origins: (cfg?.server?.allowed_origins ?? []).join('\n'),
    /** A new key, or empty for none. Left out while it stays as it is. */
    api_token: undefined as string | undefined,
    log_level: cfg?.logging?.level ?? 'info',
    retain_days: cfg?.logging?.retain_days as number | '' | undefined,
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
  // Only what was edited: these decide who can open the page.
  const server = {
    ...(form.web_port !== saved.web_port && { web_port: form.web_port }),
    ...(form.bind_address !== saved.bind_address && { bind_address: form.bind_address.trim() }),
    ...(form.allowed_hosts !== saved.allowed_hosts && { allowed_hosts: listed(form.allowed_hosts) }),
    ...(form.allowed_origins !== saved.allowed_origins && { allowed_origins: listed(form.allowed_origins) }),
    ...(form.api_token !== undefined && { api_token: form.api_token }),
  }
  const logging = {
    ...(form.log_level !== saved.log_level && { level: form.log_level }),
    ...(form.retain_days !== saved.retain_days && { retain_days: optional(form.retain_days) }),
  }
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
      ...(form.include !== saved.include && { include_extensions: listed(form.include) }),
      ...(form.exclude !== saved.exclude && { exclude_extensions: listed(form.exclude) }),
      ...(form.upload_max_gb !== saved.upload_max_gb && { upload_max_gb: optional(form.upload_max_gb) }),
    },
    ...(!same(server, {}) && { server }),
    ...(!same(logging, {}) && { logging }),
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
  /** What the change could lock out, until somebody has said yes or no. */
  const lockout = ref<string[] | null>(null)
  const dirty = computed(() => JSON.stringify(form.value) !== clean.value)
  const cores = computed(() => config.value?.system?.available_logical_cores ?? 0)

  function discard() {
    form.value = JSON.parse(clean.value)
    saveError.value = ''
    lockout.value = null
  }

  // A refresh of the settings never overwrites what somebody is typing.
  watch(config, (cfg) => {
    if (!cfg) return
    const typing = dirty.value
    clean.value = JSON.stringify(toForm(cfg))
    if (!typing) discard()
  }, { immediate: true, flush: 'sync' })

  // What was wrong is being put right.
  watch(form, () => { if (!saving.value) saveError.value = '' }, { deep: true, flush: 'sync' })

  function whyNot(e: unknown): string {
    const errors = e instanceof ConfigRefused ? e.data.errors : undefined
    if (!Array.isArray(errors) || !errors.length) {
      const code = e instanceof Error ? `config.${e.message}` : ''
      return isKey(code) ? t(code) : e instanceof Error ? e.message : String(e)
    }
    const said = errors.map(({ key, code }) => {
      const [field, why] = [`config.key.${key}`, `config.${code}`]
      return `${isKey(field) ? t(field) : key}: ${isKey(why) ? t(why) : code}`
    })
    return said.join(' · ')
  }

  /** `sure`: they were asked about [`lockout`] and said yes. */
  async function save(sure = false): Promise<boolean> {
    if (saving.value) return false
    saving.value = true
    saveError.value = ''
    const sent = JSON.stringify(form.value)
    const before = config.value
    try {
      const body = toPayload(form.value, config.value, JSON.parse(clean.value))
      await stream.putConfig({ ...body, ...(sure && { confirm_lockout: true }) } as unknown as Partial<ConfigPayload>)
      // The key is shown until here, and never again.
      const { api_token, ...rest } = JSON.parse(sent)
      if (form.value.api_token === api_token) form.value.api_token = undefined
      // Anything typed while it was on its way is still not saved. Otherwise
      // the form takes what the service made of it, if it could be read.
      if (config.value === before) clean.value = JSON.stringify(rest)
      else if (same(form.value, rest)) discard()
      lockout.value = null
      toast('success', t(body.server || body.logging ? 'settings.savedForStart' : 'settings.saved'))
      return true
    } catch (e) {
      if (e instanceof ConfigRefused && e.message === 'confirm_needed') {
        lockout.value = e.data.lockout ?? []
        return false
      }
      lockout.value = null
      saveError.value = t('settings.saveFailed', { why: whyNot(e) })
      return false
    } finally {
      saving.value = false
    }
  }

  /** Where the page will be after the next start, seen from this computer. */
  const nextAddress = computed(() => {
    const here = isLoopback(form.value.bind_address) ? '127.0.0.1' : isLoopback(location.hostname) ? '' : location.hostname
    return `http://${here || t('server.thisPc')}:${form.value.web_port}`
  })

  return { form, dirty, saving, saveError, lockout, nextAddress, cores, save, discard }
}
