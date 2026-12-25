import { effectScope, ref } from 'vue'
import { expect, it, vi } from 'vitest'
import { asset, button, calls, FakeEvents, job, mountApp, open, overview, routes, settle, status } from './helpers'
import { setApiToken } from '../src/api/auth'
import { useMedia } from '../src/composables/useMedia'
import { CARDS, showCard } from '../src/lib/homeCards'
import { en } from '../src/i18n/en'
import { el } from '../src/i18n/el'

const card = (name: string) => document.querySelector<HTMLElement>(`section[aria-label="${name}"]`)
const trouble = () => [...card('Θέλουν εσένα')!.querySelectorAll('article')]
const said = (text: string) => trouble().find((a) => a.textContent?.includes(text))!

it('says what failed, why, and gives the button that helps', async () => {
  window.innerHeight = 1080
  const copied: string[] = []
  vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText: async (s: string) => void copied.push(s) } })
  await mountApp({
    'GET /api/jobs': [
      job(1, 'Failed', { error_category: 'probe_failure', error: 'moov atom not found' }),
      job(2, 'Failed', { error_category: 'validation_failure', error: 'QC', uuid: 'uuid-2' }),
      job(3, 'Failed', { error_category: 'from_the_future', error: 'Something new\nmore' }),
      job(4, 'Failed', { error_category: 'io_disk_full', error: 'no space' }),
      job(5, 'Completed', { phase: 'skipped', error_category: 'held_after_cancel' }),
    ],
    'GET /api/assets': [
      asset(2, {
        status: 'error',
        warnings: ['output_loudness_off_target'],
        qc_report: { passed: false, findings: [{ code: 'output_loudness_off_target', severity: 'error', message: 'x', measured: '-31.0 LUFS' }] },
      }),
    ],
    'POST /api/jobs/job-3/retry': { success: true },
  })
  expect(trouble().length).toBe(5)

  button('Αντίγραψε τη διαδρομή: 1.mov', said('Το αρχείο δεν ανοίγει')).click()
  await settle()
  expect(copied).toEqual(['D:\\in\\1.mov'])

  expect(said('Η ένταση δεν είναι στον στόχο. (-31.0 LUFS)').querySelector('button')?.textContent?.trim()).toBe('Άλλαξε τον στόχο έντασης')
  // A code nobody has words for: the code and what the service said, never nothing.
  expect(said('from_the_future').textContent).toContain('Something new')
  button('Ξαναδοκίμασε: 3.mov').click()
  await settle()
  expect(calls.some((c) => c.method === 'POST' && c.path === '/api/jobs/job-3/retry')).toBe(true)

  expect(said('Γέμισε ο δίσκος').querySelector('button')?.textContent?.trim()).toBe('Δες τι μπορεί να φύγει')
  expect(said('5.mov').querySelector('button')?.textContent?.trim()).toBe('Βάλ’ το')
})

it('has a sentence and a way out for every code the service can send', () => {
  const qc = [
    'zero_duration', 'fps_mismatch', 'fps_converted', 'audio_sample_rate_not_48k', 'closed_gop_violation', 'keyframe_scan_failed',
    'missing_faststart', 'silent_audio_loudness_skipped', 'short_clip_loudnorm_dynamic', 'duration_delta_exceeded',
    'output_geometry_mismatch', 'output_pix_fmt_mismatch', 'output_color_tags_mismatch', 'output_field_order_mismatch',
    'output_audio_channels_mismatch', 'hdr_tonemapped_to_sdr', 'hdr_not_tonemapped', 'output_loudness_off_target',
    'output_true_peak_exceeded', 'output_loudness_unverified',
  ]
  const job = [
    'lease_expired', 'source_missing_on_recovery', 'cancelled', 'io_disk_full', 'probe_failure', 'profile_disabled',
    'audio_measurement_failure', 'publish_failure', 'retryable_error', 'validation_failure', 'transcode_failure', 'held_after_cancel',
  ]
  for (const key of [...qc.map((c) => `qc.${c}`), ...job.map((c) => `error.${c}`)]) {
    for (const texts of [el, en] as Record<string, string>[]) {
      expect(texts[key], key).toBeTruthy()
      expect(texts[`${key}.hint`], key).toBeTruthy()
    }
  }
})

it('shows a warning of a finished clip until somebody has read it', async () => {
  await mountApp({
    'GET /api/jobs': [job(1, 'Completed', { uuid: 'uuid-1', finished_at: '2026-01-01T00:00:00Z' })],
    'GET /api/assets': [asset(1, { warnings: ['silent_audio_loudness_skipped'] })],
  })
  expect(trouble().length).toBe(1)
  button('Το είδα: clip 1').click()
  await settle()
  expect(card('Θέλουν εσένα')!.textContent).toContain('Τίποτα. Όλα πέρασαν.')
  expect(card('Μόλις έτοιμα')!.textContent).toContain('clip 1')
})

it('leads from the clips that are gone to the library that shows only them', async () => {
  await mountApp({ 'GET /api/assets': [asset(1), asset(2, { status: 'missing' }), asset(3, { status: 'missing' })] })
  expect(trouble()[0]!.textContent).toContain('Λείπουν 2 έτοιμα αρχεία')
  button('Δες τα: clip 2, clip 3').click()
  await settle()
  expect(document.querySelectorAll('[data-clip]').length).toBe(2)
})

it('writes the room on the disk, and nothing it does not know', async () => {
  await mountApp()
  expect(card('Χώρος')!.textContent).toContain('1,4 TB')
  expect(card('Χώρος')!.textContent).toContain('γεμίζει σε περίπου 23 ημέρες')
  expect(card('Ταχύτητα')).toBeNull()
  routes['GET /api/v2/overview'] = overview({
    target: null, watch: null, fill: { bytes: null, days: 0, per_day: null, days_left: null }, bin: { assets: 2, bytes: null },
  })
  await open('/queue')
  await open('/home')
  const text = card('Χώρος')!.textContent!
  expect(text).toContain('δεν απαντά')
  expect(text).toContain('2 κλιπ είναι στον κάδο')
  expect(text).not.toMatch(/NaN|null|undefined| 0 B/)
})

it('shows the cards that were chosen, and always what runs and what needs somebody', async () => {
  await open('/settings/look')
  await mountApp()
  const boxes = [...document.querySelectorAll<HTMLInputElement>('input[role=switch]')]
  expect(boxes.map((b) => b.checked)).toEqual([true, true, false, true])
  for (const b of boxes) b.click()
  await open('/home')
  expect([...document.querySelectorAll('.home section')].map((s) => s.getAttribute('aria-label'))).toEqual([
    'Τώρα τρέχουν', 'Θέλουν εσένα', 'Ταχύτητα',
  ])
  for (const c of CARDS) showCard(c, c !== 'speed')
})

it('can stop waiting for a folder', async () => {
  await mountApp({
    'GET /api/service/status': status({ state: 'stopped', running: false, waiting_for_folder: true, start_error: 'Ingest did not start: x' }),
    'POST /api/service/stop': { success: true },
  })
  expect(document.querySelectorAll('.notice').length).toBe(1)
  button('Μην περιμένεις').click()
  await settle()
  expect(calls.filter((c) => c.path === '/api/service/stop').length).toBe(1)
})

it('sends the key for a picture in a header, and lets the picture go', async () => {
  let look: (seen: { isIntersecting: boolean }[]) => void = () => {}
  vi.stubGlobal('IntersectionObserver', class {
    constructor(f: typeof look) { look = f }
    observe() {}
    disconnect() {}
  })
  const made = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:x')
  const freed = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})
  setApiToken('right-key')
  const thumb = '/api/v2/assets/uuid-1/thumb'
  await mountApp({
    'GET /api/jobs': [job(1, 'Completed', { uuid: 'uuid-1' })],
    'GET /api/assets': [asset(1, { analysis: { thumb: `${thumb}?v=1` } })],
    [`GET ${thumb}`]: {},
  })
  const asked = () => calls.filter((c) => c.path.includes('/thumb'))
  expect(asked().length).toBe(0)
  look([{ isIntersecting: true }])
  await settle()
  expect(asked().map((c) => [c.path, c.headers.get('X-Api-Token')])).toEqual([[`${thumb}?v=1`, 'right-key']])
  expect(document.querySelector('img')?.getAttribute('src')).toBe('blob:x')
  look([{ isIntersecting: false }])
  await settle()
  expect(freed).toHaveBeenCalledTimes(made.mock.calls.length)
  expect(document.querySelector('img')).toBeNull()
  setApiToken('')
})

it('asks for the numbers only while it is on screen', async () => {
  await mountApp()
  vi.useFakeTimers({ toFake: ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval'] })
  const see = vi.spyOn(document, 'visibilityState', 'get')
  const asked = () => calls.filter((c) => c.path === '/api/v2/overview').length
  try {
    // Twice, as looking away and back twice must not leave two timers.
    for (const v of ['hidden', 'visible', 'hidden', 'visible'] as const) {
      see.mockReturnValue(v)
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(10)
    }
    const before = asked()
    await vi.advanceTimersByTimeAsync(121_000)
    expect(asked() - before).toBe(2)
    see.mockReturnValue('hidden')
    document.dispatchEvent(new Event('visibilitychange'))
    calls.length = 0
    await vi.advanceTimersByTimeAsync(300_000)
    expect(asked()).toBe(0)
  } finally {
    vi.useRealTimers()
    see.mockRestore()
  }
  expect(FakeEvents.all.length).toBeGreaterThan(0)
})

it('puts whoever asked for more troubles on the first new one', async () => {
  window.innerHeight = 700
  await mountApp({ 'GET /api/jobs': [1, 2, 3, 4, 5].map((n) => job(n, 'Failed')) })
  const all = trouble().length
  const more = [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes('Δείξε κι άλλα'))!
  more.focus()
  more.click()
  await settle()
  expect(trouble()[all]!.contains(document.activeElement)).toBe(true)
  window.innerHeight = 1080
})

it('does not call it well when a file was skipped because the same one failed', async () => {
  await mountApp({
    'GET /api/jobs': [
      job(1, 'Completed', { phase: 'skipped', uuid: 'uuid-1' }),
      job(2, 'Completed', { phase: 'skipped', uuid: 'uuid-1' }),
      job(3, 'Completed', { phase: 'skipped', uuid: 'uuid-3' }),
      job(4, 'Completed', { phase: 'completed', uuid: 'uuid-4' }),
    ],
    'GET /api/assets': [
      asset(1, { status: 'error', warnings: ['source_probe_failed'] }),
      asset(3),
      asset(4, { status: 'error', warnings: ['output_loudness_off_target'] }),
    ],
    'DELETE /api/jobs/job-1': { success: true },
    'DELETE /api/jobs/job-2': { success: true },
  })
  // One card for the file and its copy, one for what was made and is not good.
  expect(trouble()).toHaveLength(2)
  expect(said('4.mov').textContent).toContain('Δες το στη βιβλιοθήκη')
  expect(said('4.mov').textContent).not.toContain('Ξαναδοκίμασε')
  await open('/queue')
  const chips = [...document.querySelectorAll('.history .chip')].map((c) => c.textContent!.trim())
  expect(chips.sort()).toEqual(['Δεν πέρασε τον έλεγχο ποιότητας', 'Το ίδιο αρχείο είχε αποτύχει', 'Το ίδιο αρχείο είχε αποτύχει', 'Υπάρχει ήδη'])
  await open('/home')
  calls.length = 0
  button(/1\.mov/.test(trouble().map((e) => e.textContent).join()) ? 'Αγνόησέ το: 1.mov' : 'Αγνόησέ το: 2.mov').click()
  await settle()
  expect(calls.filter((c) => c.path.startsWith('/api/jobs/job-')).map((c) => c.path).sort()).toEqual(expect.arrayContaining([
    expect.stringContaining('job-1'), expect.stringContaining('job-2'),
  ]))
})

const ALREADY = 'Skipped: this media already failed QC on source_probe_failed under the current settings'
const files = (n: number) => job(n, 'Completed', { phase: 'skipped', uuid: 'gone', fingerprint: 77, error: ALREADY })
const history = () => [...document.querySelectorAll('.history li')].map((c) => c.textContent!.replace(/\s+/g, ' ').trim())

it('knows the copies of a file that failed, also when the first failure is gone', async () => {
  await mountApp({
    'GET /api/jobs': [
      job(1, 'Failed', { uuid: 'uuid-9', fingerprint: 77, error_category: 'probe_failure' }),
      files(2),
      files(3),
      job(4, 'Completed', { phase: 'skipped', uuid: 'uuid-4', fingerprint: 5, error: 'Skipped: an identical asset is already ingested' }),
    ],
    'GET /api/assets': [asset(4)],
  })
  // The first one, and one for its two copies.
  expect(trouble()).toHaveLength(2)
  expect(trouble().filter((x) => x.textContent!.includes('Ξαναδοκίμασε'))).toHaveLength(2)
  await open('/queue')
  expect(history().filter((x) => x.startsWith('Το ίδιο αρχείο είχε αποτύχει'))).toHaveLength(2)
  expect(history().filter((x) => x.startsWith('Υπάρχει ήδη'))).toEqual([expect.stringContaining('4.mov')])
})

const PATH = 'D:/in/again.mov'
const made = (n: number, day: number, over = {}) =>
  job(n, 'Completed', { phase: 'completed', uuid: `uuid-${n}`, fingerprint: 77, finished_at: `2026-12-0${day}T10:00:00Z`, ...over })
const bad = { status: 'error', warnings: ['output_loudness_off_target'] }

it('asks for nothing more once the same file is ready, and says so where it failed', async () => {
  await mountApp({
    'GET /api/jobs': [
      made(1, 1, { input_path: PATH }),
      made(2, 2, { phase: 'skipped', uuid: 'uuid-1', error: ALREADY }),
      made(3, 3, { input_path: PATH }),
      made(4, 1, { fingerprint: 78 }),
    ],
    'GET /api/assets': [asset(1, bad), asset(3), asset(4, bad)],
  })
  expect(trouble().map((x) => x.querySelector('.name')!.textContent)).toEqual(['4.mov'])
  await open('/queue')
  expect(history().filter((x) => x.includes('Υπάρχει νεότερη έκδοση'))).toHaveLength(2)
  await open('/library/all/uuid-4')
  expect(document.querySelector('.detail')!.textContent).not.toContain('Υπάρχει νεότερη')
  await open('/library/all/uuid-1')
  expect(document.querySelector('.detail')!.textContent).toContain('Υπάρχει νεότερη έκδοση, έτοιμη')
  button('Δες τη').click()
  await settle()
  expect(location.hash).toContain('uuid-3')
})

it('hides no failure for a clip that is older, or of a file that only looks the same', async () => {
  await mountApp({
    'GET /api/jobs': [
      // Ready first, and the same place failed afterwards.
      made(1, 1, { input_path: PATH }),
      made(2, 2, { input_path: PATH }),
      // Another cut of the same master: the same three pieces, another name.
      made(3, 1),
      made(4, 3),
      made(5, 2),
      job(6, 'Failed', { fingerprint: 77, error_category: 'probe_failure', finished_at: '2026-12-02T10:00:00Z' }),
    ],
    'GET /api/assets': [asset(1), asset(2, bad), asset(3, bad), asset(4), asset(5, bad)],
  })
  expect(trouble().map((x) => x.querySelector('.name')!.textContent!.trim()).sort()).toEqual(['3.mov', '5.mov', '6.mov', 'again.mov'])
  await open('/queue')
  expect(document.querySelector('.history')!.textContent).not.toContain('Υπάρχει νεότερη')
  await open('/library/all/uuid-2')
  expect(document.querySelector('.detail')!.textContent).not.toContain('Υπάρχει νεότερη')
})

it('lays the progress over the film of the file, asked for once, and stays a plain bar without one', async () => {
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:film')
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})
  const running = (n: number, over = {}) => job(n, 'Processing', { progress: 40, ...over })
  await mountApp({
    'GET /api/jobs': [running(1, { duration_ms: 60_000 }), running(2, { duration_ms: 60_000 }), running(3)],
    'GET /api/v2/jobs/job-1/film': {},
  })
  const bars = () => [...document.querySelectorAll<HTMLElement>('.home [role=progressbar]')]
  expect(bars().map((b) => b.classList.contains('film'))).toEqual([true, false, false])
  expect(bars()[0]!.style.backgroundImage).toContain('blob:film')
  FakeEvents.last.say('job_update', { job: running(2, { duration_ms: 60_000, progress: 50 }) })
  await settle()
  // The third has no length yet, so nothing could be drawn.
  expect(calls.filter((c) => c.path.endsWith('/film')).map((c) => c.path)).toEqual(['/api/v2/jobs/job-1/film', '/api/v2/jobs/job-2/film'])
})

it('does not let films that take long hold up the other pictures', async () => {
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:x')
  const asked: string[] = []
  vi.stubGlobal('fetch', (path: string) => {
    asked.push(path)
    return path.endsWith('/film') ? new Promise(() => {}) : Promise.resolve(new Response('x'))
  })
  const scope = effectScope()
  scope.run(() => {
    for (let i = 0; i < 6; i++) useMedia(() => `/api/v2/jobs/slow-${i}/film`, ref(true))
    useMedia(() => '/api/v2/assets/slow/thumbnail', ref(true))
  })
  await settle()
  expect(asked).toEqual(['/api/v2/jobs/slow-0/film', '/api/v2/assets/slow/thumbnail'])
  scope.stop()
  vi.unstubAllGlobals()
})
