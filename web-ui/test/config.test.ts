import { shallowRef } from 'vue'
import { expect, it, vi } from 'vitest'
import { createConfigForm, toForm, toPayload } from '../src/composables/useConfigForm'
import type { ConfigPayload } from '../src/composables/useEventStream'

const loaded = (): ConfigPayload => ({
  paths: { watch_folder: 'D:\\in', target_folder: 'D:\\out', input_folders: [{ path: 'D:\\spots', content_type: 'spot' }] },
  encoding: { preset: 'medium', ffmpeg_threads: 0, cpu_cores: 0, audio_codec: 'aac', audio_bitrate: '320k', tune: 'film', probesize: '50M', analyzeduration: '50M' },
  audio_policy: { mode: 'ebu_r128', codec: 'aac', bitrate: '320k', sample_rate_hz: 44100, channels: 1, channel_layout: 'mono', dual_mono: false, preserve_original: true },
  profiles: {
    a: { enabled: true, crf: 22, maxrate: '20M', bufsize: '30M' },
    b: { enabled: false, crf: 21, maxrate: '15M', bufsize: '25M' },
    c: { enabled: true, crf: 18, maxrate: '8M', bufsize: '12M' },
  },
  ingestion: { settle_secs: 5, poll_secs: 10, max_concurrency: 2, stable_polls_min: 2, retry_policy: 'x', auto_retry_on_start: true, max_attempts: 2, retry_delay_ms: 0, clean_source_after_success: false },
  logging: { level: 'info' },
  initialized: true,
})

function setup() {
  const config = shallowRef<ConfigPayload | null>(loaded())
  const putConfig = vi.fn(async () => {
    config.value = loaded()
  })
  const form = createConfigForm({ config, putConfig, fetchConfig: vi.fn() } as never)
  return { config, putConfig, form }
}

it('sends back what the page does not show exactly as it was', () => {
  const cfg = loaded()
  const sent = toPayload(toForm(cfg), cfg)
  expect(sent.audio_policy).toMatchObject({ sample_rate_hz: 44100, channels: 1, channel_layout: 'mono', preserve_original: true })
  expect(JSON.stringify(sent)).not.toContain('enabled')
  // B has a rate of its own, which the one HD field must not flatten.
  expect(sent.profile_b).toEqual({ crf: 21 })
  expect(sent.ingestion.retry_delay_ms).toBe(0)
  expect(sent.paths.input_folders).toEqual([{ path: 'D:\\spots', content_type: 'spot', folder: null, priority: null }])
})

it('gives the HD rate to B only when it was edited, and drops empty fields', () => {
  const cfg = loaded()
  const form = toForm(cfg)
  form.hd_maxrate = '25M'
  form.lufs = ''
  form.input_folders.push({ path: '  ', content_type: '', folder: '', priority: 'high' })
  const sent = toPayload(form, cfg)
  expect(sent.profile_b).toEqual({ crf: 21, maxrate: '25M', bufsize: '30M' })
  expect(sent.audio_policy.target_lufs).toBeUndefined()
  expect(sent.paths.input_folders).toHaveLength(1)
})

it('a refresh never overwrites an edit, and discard brings the saved values', () => {
  const { config, form } = setup()
  expect(form.dirty.value).toBe(false)
  form.form.value.crf_a = 30
  config.value = loaded()
  expect(form.form.value.crf_a).toBe(30)
  expect(form.dirty.value).toBe(true)
  form.discard()
  expect(form.form.value.crf_a).toBe(22)
  expect(form.dirty.value).toBe(false)
})

it('keeps what was typed during a save, and what a refused save had', async () => {
  const { form, putConfig } = setup()
  form.form.value.crf_a = 30
  putConfig.mockImplementationOnce(async () => {
    form.form.value.crf_b = 40
  })
  expect(await form.save()).toBe(true)
  expect(form.dirty.value).toBe(true)
  expect(form.form.value).toMatchObject({ crf_a: 30, crf_b: 40 })

  putConfig.mockRejectedValueOnce(new Error('crf: too big'))
  expect(await form.save()).toBe(false)
  expect(form.saveError.value).toContain('crf: too big')
  expect(form.form.value.crf_b).toBe(40)
})

it('builds on what was saved, though the settings could not be read back', async () => {
  const { form, putConfig } = setup()
  const sent = () => (putConfig.mock.calls as unknown[][]).at(-1)![0] as ReturnType<typeof toPayload>
  putConfig.mockImplementation(async () => {})
  form.form.value.crf_a = 30
  form.form.value.hd_maxrate = '25M'
  await form.save()
  expect(form.dirty.value).toBe(false)
  form.form.value.crf_b = 40
  form.discard()
  expect(form.form.value).toMatchObject({ crf_a: 30, crf_b: 21, hd_maxrate: '25M' })
  // B got the 25M too, so it has to hear about the way back.
  form.form.value.hd_maxrate = '20M'
  await form.save()
  expect(sent().profile_b).toMatchObject({ maxrate: '20M' })
})
