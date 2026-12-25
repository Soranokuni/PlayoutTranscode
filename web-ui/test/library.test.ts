import { nextTick } from 'vue'
import { expect, it, vi } from 'vitest'
import { asset, button, calls, FakeEvents, mountApp, open, overview, routes, settle } from './helpers'
import {
  addUploads, clearUploads, dropUpload, pauseUpload, recallUploads, reason, resumeUpload, uploads,
} from '../src/composables/useUploads'
import type { AssetRecord } from '../src/composables/useEventStream'
import { frameAt, onFrame } from '../src/lib/clips'

const HOSTILE = '<img src=x onerror="window.__xss=1">'
const long = (n: number, over = {}) => asset(n, { duration_ms: 60_000, trim_out_ms: 60_000, fps_num: 25, fps_den: 1, ...over })
const panel = () => document.querySelector<HTMLElement>('.library > .detail')!
const name = () => panel().querySelector<HTMLInputElement>('input.name')!
const cards = () => [...document.querySelectorAll<HTMLElement>('[data-clip]')]
const sent = (method: string) => calls.filter((c) => c.method === method)
/** One after the other, with the page drawn in between, as from a keyboard. */
const press = async (el: Element, key: string, over = {}) => {
  el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...over }))
  await nextTick()
}
const dialog = () => document.querySelector<HTMLElement>('.dialog')!
const type = (el: HTMLInputElement, value: string) => {
  el.value = value
  el.dispatchEvent(new Event('input'))
}

it('keeps the clip that is open when another comes in above it', async () => {
  await mountApp({ 'GET /api/assets': [long(1), long(2)] })
  await open('/library')
  expect(name().value).toBe('clip 1')
  routes['GET /api/assets'] = [long(9), long(1), long(2)]
  FakeEvents.last.say('assets_changed', {})
  await vi.waitFor(() => expect(cards().length).toBe(3), 3000)
  expect(name().value).toBe('clip 1')

  cards()[2]!.click()
  await settle()
  expect(name().value).toBe('clip 2')
  expect(location.hash).toBe('#/library/all/uuid-2')
})

it('renames, and shows the name of the service when it is refused', async () => {
  await mountApp({
    'GET /api/assets': [long(1)],
    'PUT /api/assets/uuid-1/rename': () => ({ status: 422, body: { error: 'too long' } }),
  })
  await open('/library')
  name().focus()
  type(name(), `  ${HOSTILE} `)
  await settle()
  name().blur()
  name().dispatchEvent(new Event('blur'))
  await settle()
  expect(JSON.parse(sent('PUT')[0]!.body)).toEqual({ display_name: HOSTILE })
  expect(document.querySelector('.toasts')?.textContent).toContain('too long')
  expect(name().value).toBe('clip 1')

  // Esc leaves everything as it was.
  type(name(), 'other')
  await settle()
  await press(name(), 'Escape')
  await settle()
  name().dispatchEvent(new Event('blur'))
  await settle()
  expect(sent('PUT').length).toBe(1)
})

it('trims by whole frames with the keys, and saves only when told to', async () => {
  await mountApp({
    'GET /api/assets': [long(1), long(2)],
    'GET /api/assets/uuid-1': () => ({
      body: long(1, sent('PUT').length ? { trim_in_ms: 1040, trim_out_ms: 59_960 } : {}),
    }),
    'PUT /api/assets/uuid-1/trim': {},
    'POST /api/v2/assets/uuid-1/play': () => ({ status: 409, body: { error: 'file_missing' } }),
  })
  await open('/library')
  const [from, to] = [...panel().querySelectorAll('[role=slider]')]
  await press(from!, 'ArrowRight', { shiftKey: true })
  await press(from!, 'ArrowRight')
  await press(to!, 'ArrowLeft')
  await press(to!, 'ArrowRight')
  await press(to!, 'ArrowRight')
  await press(to!, 'ArrowLeft')
  await settle()
  expect(from!.getAttribute('aria-valuenow')).toBe('1040')
  expect(to!.getAttribute('aria-valuenow')).toBe('59960')
  // The picture is the one of the cut, not of the step before it.
  const clockNow = () => panel().querySelector('.clock')!.textContent
  expect(clockNow()).toBe('0:59.920')
  await press(from!, 'ArrowRight')
  expect(clockNow()).toBe('0:01.080')
  await press(from!, 'ArrowLeft')
  // The start never passes the end.
  await press(from!, 'End')
  await settle()
  expect(from!.getAttribute('aria-valuenow')).toBe('59920')
  await press(from!, 'Home')
  await press(from!, 'ArrowRight', { shiftKey: true })
  await press(from!, 'ArrowRight')
  await settle()
  expect(sent('PUT').length).toBe(0)

  // It waits while another clip is looked at.
  cards()[1]!.click()
  await settle()
  expect(panel().textContent).not.toContain('Σώσε')
  cards()[0]!.click()
  await settle()
  button('Σώσε', panel()).focus()
  button('Σώσε', panel()).click()
  await settle()
  // The button is gone, and whoever used the keyboard is still in the panel.
  expect(panel().contains(document.activeElement)).toBe(true)
  expect(JSON.parse(sent('PUT')[0]!.body)).toEqual({ trim_in_ms: 1040, trim_out_ms: 59_960 })
  expect([...panel().querySelectorAll('button')].some((b) => b.textContent?.trim() === 'Σώσε')).toBe(false)
})

it('says so when the trim was changed elsewhere meanwhile', async () => {
  await mountApp({ 'GET /api/assets': [long(1)], 'GET /api/assets/uuid-1': long(1, { trim_in_ms: 5000 }) })
  await open('/library')
  await press(panel().querySelector('[role=slider]')!, 'ArrowRight', { shiftKey: true })
  await settle()
  FakeEvents.last.say('assets_changed', { uuid: 'uuid-1' })
  await settle()
  expect(panel().textContent).toContain('άλλαξε από αλλού')
  expect(panel().querySelector('[role=slider]')!.getAttribute('aria-valuenow')).toBe('1000')
  button('Άκυρο', panel()).click()
  await settle()
  expect(panel().querySelector('[role=slider]')!.getAttribute('aria-valuenow')).toBe('5000')
})

it('makes a sub-clip of the two ends and leaves the file as it was', async () => {
  await mountApp({
    'GET /api/assets': [long(1)],
    'POST /api/assets/uuid-1/subclip': { uuid: 'uuid-7' },
    'GET /api/assets/uuid-7': long(7, { parent_uuid: 'uuid-1', trim_in_ms: 1000 }),
  })
  await open('/library')
  await press(panel().querySelector('[role=slider]')!, 'ArrowRight', { shiftKey: true })
  await settle()
  button('Κάν’ το sub-clip', panel()).click()
  await settle()
  panel().querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
  await settle()
  const made = calls.find((c) => c.path.endsWith('/subclip'))!
  expect(JSON.parse(made.body)).toEqual({ display_name: 'clip 1 (1)', trim_in_ms: 1000, trim_out_ms: 60_000 })
  expect(panel().querySelector('.rows')?.textContent).toContain('clip 7')
  expect(panel().querySelector('[role=slider]')!.getAttribute('aria-valuenow')).toBe('0')
})

it('plays with a ticket and never puts the token in an address', async () => {
  sessionStorage.setItem('x', '1')
  await mountApp({
    'GET /api/assets': [long(1)],
    'POST /api/v2/assets/uuid-1/play': { url: '/api/v2/play/ticket-1' },
  })
  await open('/library')
  button('Παίξε', panel()).click()
  await settle()
  const video = panel().querySelector('video')!
  expect(video.getAttribute('src')).toBe('/api/v2/play/ticket-1')

  routes['HEAD /api/v2/play/ticket-1'] = {}
  video.dispatchEvent(new Event('error'))
  await settle()
  expect(panel().textContent).toContain('Ο browser δεν παίζει αυτό το αρχείο')
})

it('takes no address for a film but one of the service', async () => {
  await mountApp({
    'GET /api/assets': [long(1)],
    'POST /api/v2/assets/uuid-1/play': { url: 'https://example.test/a.mp4' },
  })
  await open('/library')
  button('Παίξε', panel()).click()
  await settle()
  expect(panel().querySelector('video')!.getAttribute('src')).toBeNull()
})

it('says before a deletion whether Aether has the clip', async () => {
  const use = (over = {}) => ({ known: true, truncated: false, used: [], ...over })
  await mountApp({ 'GET /api/assets': [long(1)], 'POST /api/v2/in-use/check': use() })
  await open('/library')
  const ask = async (body: unknown) => {
    routes['POST /api/v2/in-use/check'] = body
    button('Στον κάδο', panel()).click()
    await settle()
    const text = dialog().textContent!
    button('Άκυρο', dialog()).click()
    await settle()
    return text
  }
  expect(await ask(use())).toContain('Δεν είναι στο πρόγραμμα')
  const used = { uuid: 'uuid-1', by_uuid: 'uuid-5', display_name: HOSTILE, client: 'a', at: '2026-01-01T12:20:00Z' }
  const now = await ask(use({ used: [{ ...used, fresh: true }] }))
  expect(now).toContain('Ο Aether το έχει στο πρόγραμμα')
  expect(now).toContain(HOSTILE)
  expect(await ask(use({ used: [{ ...used, fresh: false }] }))).toContain('ήταν στο πρόγραμμα')
  // Nothing known, half known and no answer are never "not in use".
  for (const body of [use({ known: false }), use({ truncated: true }), () => ({ status: 500 })]) {
    expect(await ask(body)).not.toContain('Δεν είναι στο πρόγραμμα')
  }
  expect(document.querySelector('.dialog img')).toBeNull()
})

it('empties the bin of what was on screen, and of nothing else', async () => {
  const gone = (n: number) => asset(n, { deleted_at: '2026-01-01T00:00:00Z', original_virtual_folder: '/a' })
  const bin = (...all: unknown[]) => () => ({ body: all, headers: { 'X-Total-Count': String(all.length) } })
  await mountApp({
    'GET /api/recycle-bin': bin(gone(1), gone(2), gone(4), gone(5)),
    'GET /api/v2/overview': async () => {
      await new Promise((r) => setTimeout(r, 60))
      return { body: overview({ bin: { assets: 4, bytes: 5e9 } }) }
    },
    'DELETE /api/assets/uuid-1/purge': { media_removed: true },
    'DELETE /api/assets/uuid-4/purge': () => ({ status: 409, body: { error: 'not_in_bin' } }),
    'DELETE /api/assets/uuid-5/purge': { media_removed: false, cleanup_failures: ['in use by another process'] },
    'DELETE /api/assets/uuid-2/purge': () => ({ status: 500, body: { error: 'locked' } }),
  })
  await open('/library/bin')
  await vi.waitFor(() => expect(cards().length).toBe(4), 3000)
  button('Άδειασε τον κάδο…').click()
  await nextTick()
  // At once: a folder that answers late must not let another question in between.
  expect(dialog().textContent).toContain('4 κλιπ')
  await vi.waitFor(() => expect(dialog().textContent).toContain('GB'))
  // Somebody else bins one more while the question is open.
  routes['GET /api/recycle-bin'] = bin(gone(3), gone(1), gone(2), gone(4), gone(5))
  FakeEvents.last.say('assets_changed', {})
  await settle()
  button('Σβήσ’ τα οριστικά').click()
  await settle()
  expect(sent('DELETE').map((c) => c.path)).toEqual([
    1, 2, 4, 5,
  ].map((n) => `/api/assets/uuid-${n}/purge?delete_file=true&only_binned=true`))
  const said = document.querySelector('.toasts')!.textContent
  expect(said).toContain('Σβήστηκαν 2 κλιπ')
  expect(said).toContain('Επανήλθε στο μεταξύ')
  expect(said).toContain('Έμεινε στον δίσκο 1 αρχείο')
  expect(said).toContain('locked')
})

it('brings a clip back from the bin', async () => {
  await mountApp({
    'GET /api/recycle-bin': [asset(1, { deleted_at: '2026-01-01T00:00:00Z' })],
    'POST /api/assets/uuid-1/restore': {},
    'GET /api/assets/uuid-1': asset(1),
  })
  await open('/library/bin')
  await vi.waitFor(() => expect(cards().length).toBe(1), 3000)
  expect(name().readOnly).toBe(true)
  button('Επαναφορά', panel()).click()
  await settle()
  expect(sent('POST').map((c) => c.path)).toContain('/api/assets/uuid-1/restore')
})

it('moves between the cards with the arrows, with one stop for Tab', async () => {
  await mountApp({ 'GET /api/assets': [long(1), long(2), long(3)] })
  await open('/library')
  expect(cards().map((c) => c.tabIndex)).toEqual([0, -1, -1])
  cards()[0]!.focus()
  await press(cards()[0]!, 'ArrowRight')
  await settle()
  expect(document.activeElement).toBe(cards()[1])
  expect(cards().map((c) => c.tabIndex)).toEqual([-1, 0, -1])
  // Looking is not picking.
  expect(name().value).toBe('clip 1')
})

it('draws only a part of a very large library', async () => {
  await mountApp({ 'GET /api/assets': Array.from({ length: 5000 }, (_, i) => asset(i)).slice(0, 1000) })
  await open('/library')
  expect(cards().length).toBeLessThanOrEqual(240)
})

const file = (bytes: number, called = 'a.mov') => new File([new Uint8Array(bytes)], called, { lastModified: 5 })
const clear = async () => {
  for (const u of uploads.value) await dropUpload(u.key)
}

it('sends a file in pieces, and goes on from where the service got to', async () => {
  let have = 0
  let answers = 0
  const MB = 1024 * 1024
  await mountApp({
    'POST /api/v2/ingest': { upload_id: 'up-1', offset: 0 },
    'PUT /api/v2/ingest/up-1': (init: RequestInit, url: URL) => {
      expect(new Headers(init.headers).get('X-Aether-Client')).toBe('web-ui')
      if (++answers === 2) return { status: 409, body: { error: 'offset_mismatch', offset: have } }
      expect(Number(url.searchParams.get('offset'))).toBe(have)
      have += (init.body as Blob).size
      return { body: { offset: have, state: have >= 9 * MB ? 'accepted' : 'receiving' } }
    },
    'GET /api/v2/ingest/up-1': () => ({ body: { offset: have, state: have >= 9 * MB ? 'accepted' : 'receiving' } }),
  })
  addUploads([file(9 * MB)], { type: 'spot', folder: '/Spots' })
  await vi.waitFor(() => expect(uploads.value[0]!.state).toBe('done'), 6000)
  expect(JSON.parse(sent('POST')[0]!.body)).toEqual({ filename: 'a.mov', size_bytes: 9 * MB, content_type: 'spot', folder: '/Spots' })
  expect(localStorage.getItem('playout-transcode.uploads')).toBeNull()
  await clear()
}, 10_000)

it('goes on with a file of an earlier page once it is picked again', async () => {
  localStorage.setItem('playout-transcode.uploads', JSON.stringify([
    { id: 'up-2', name: 'a.mov', size: 100, modified: 5 }, { id: 'old', name: 'b.mov', size: 1, modified: 1 },
  ]))
  await mountApp({
    'GET /api/v2/ingest/up-2': { offset: 40, state: 'receiving' },
    'PUT /api/v2/ingest/up-2': { offset: 100, state: 'accepted' },
  })
  await recallUploads()
  expect(uploads.value.map((u) => [u.name, u.state, u.sent])).toEqual([['a.mov', 'lost', 40]])
  // Another file with the same name is another upload.
  routes['POST /api/v2/ingest'] = () => ({ status: 415, body: { error: 'extension_not_accepted' } })
  addUploads([file(99)], {})
  await vi.waitFor(() => expect(uploads.value[1]?.state).toBe('failed'))
  expect(reason(uploads.value[1]!.why!)).toContain('δεν γίνεται δεκτός')
  addUploads([file(100)], {})
  await vi.waitFor(() => expect(uploads.value[0]!.state).toBe('done'))
  expect(sent('PUT').map((c) => c.path)).toEqual(['/api/v2/ingest/up-2?offset=40'])
  await clear()
})

it.each(['stays', 'opens another'])('saves no trim over one of Aether when somebody %s meanwhile', async (what) => {
  await mountApp({
    'GET /api/assets': [long(1), long(2)],
    'GET /api/assets/uuid-1': async () => {
      await new Promise((r) => setTimeout(r, 40))
      return { body: long(1, { trim_in_ms: 5000 }) }
    },
    'PUT /api/assets/uuid-1/trim': {},
  })
  await open('/library')
  await press(panel().querySelector('[role=slider]')!, 'ArrowRight')
  button('Σώσε', panel()).click()
  await nextTick()
  if (what === 'opens another') {
    cards()[1]!.click()
    await new Promise((r) => setTimeout(r, 80))
    cards()[0]!.click()
  }
  await vi.waitFor(() => expect(panel().textContent).toContain('αλλού'))
  expect(sent('PUT')).toEqual([])
  button('Άκυρο', panel()).click()
  await settle()
})

it('counts the files that stayed, not the clips that shared one', async () => {
  // Of the test before one may still be on screen.
  const kept = () => document.querySelector('.toasts')?.textContent?.match(/στον δίσκο/g)?.length ?? 0
  const file = 'D:\\out\\same.mp4'
  let left = 2
  const purge = () => (--left ? { body: { media_removed: false, warnings: ['1 other reference'] } } : { body: { media_removed: true } })
  await mountApp({
    'GET /api/recycle-bin': [1, 2].map((n) => asset(n, { deleted_at: '2026-01-01T00:00:00Z', current_path: file })),
    'DELETE /api/assets/uuid-1/purge': purge,
    'DELETE /api/assets/uuid-2/purge': purge,
  })
  await open('/library/bin')
  await vi.waitFor(() => expect(cards().length).toBe(2), 3000)
  button('Άδειασε τον κάδο…').click()
  await settle()
  const before = kept()
  button('Σβήσ’ τα οριστικά').click()
  await settle()
  expect(sent('DELETE').length).toBe(2)
  expect(document.querySelector('.toasts')!.textContent).toContain('Σβήστηκαν 2 κλιπ')
  expect(kept()).toBe(before)
})

it('keeps what arrived when the disk fills up, and frees it when the row goes', async () => {
  let full = true
  await mountApp({
    'POST /api/v2/ingest': { upload_id: 'up-3', offset: 0 },
    'PUT /api/v2/ingest/up-3': () =>
      full ? { status: 507, body: { error: 'not_enough_space' } } : { status: 422, body: { error: 'not_media' } },
    'DELETE /api/v2/ingest/up-3': {},
  })
  addUploads([file(10)], {})
  await vi.waitFor(() => expect(uploads.value[0]!.state).toBe('paused'))
  expect(reason(uploads.value[0]!.why!)).toContain('Δεν χωράει')
  // Another tab has one too, and it stays in the memory.
  const kept = JSON.parse(localStorage.getItem('playout-transcode.uploads')!)
  localStorage.setItem('playout-transcode.uploads', JSON.stringify([...kept, { id: 'theirs', name: 'x.mov', size: 1, modified: 1 }]))
  full = false
  resumeUpload(uploads.value[0]!.key)
  await vi.waitFor(() => expect(uploads.value[0]!.state).toBe('failed'))
  expect(JSON.parse(localStorage.getItem('playout-transcode.uploads')!).map((k: { id: string }) => k.id)).toEqual(['theirs'])
  clearUploads()
  await vi.waitFor(() => expect(sent('DELETE').map((c) => c.path)).toEqual(['/api/v2/ingest/up-3']))
  expect(uploads.value).toEqual([])
  localStorage.clear()
})

it('pauses at once, also while it waits for the next try', async () => {
  await mountApp({ 'POST /api/v2/ingest': () => ({ status: 429, body: { error: 'too_many_uploads' } }) })
  addUploads([file(10), file(11, 'b.mov')], {})
  await vi.waitFor(() => expect(uploads.value[0]!.state).toBe('retrying'))
  pauseUpload(uploads.value[0]!.key)
  await vi.waitFor(() => expect(uploads.value[1]!.state).toBe('retrying'), 300)
  expect(uploads.value[0]!.state).toBe('paused')
  await clear()
})

it('finds the frame that is on screen at every rate', () => {
  for (const [num, den] of [[25, 1], [30000, 1001], [24000, 1001]]) {
    const c = asset(1, { fps_num: num, fps_den: den, duration_ms: 7_200_010 }) as unknown as AssetRecord
    for (let i = 0; i < 100_000; i++) {
      const ms = Math.round((i * 1000 * den!) / num!)
      // Where it was asked to be, and a hair inside as the player reports it.
      if (frameAt(ms, c) !== ms || frameAt(ms + 1, c) !== ms) throw new Error(`${num}/${den}: frame ${i}`)
    }
    expect(onFrame(7_200_010, c)).toBe(7_200_010)
  }
})

it('does not take a full upload queue for a wrong key', async () => {
  await mountApp({ 'POST /api/v2/ingest': () => ({ status: 429, body: { error: 'too_many_uploads' } }) })
  addUploads([file(10)], {})
  await vi.waitFor(() => expect(uploads.value[0]!.state).toBe('retrying'))
  expect(document.querySelector('input[type=password]')).toBeNull()
  await clear()
})

it('draws the loudness, with gaps, and leads to the moment', async () => {
  await mountApp({
    'GET /api/assets': [long(1, { analysis: { waveform: '/api/v2/assets/uuid-1/waveform?v=1' }, loudness: { integrated_lufs: -18.9, output_lufs: -23.1 } })],
    'GET /api/v2/assets/uuid-1/waveform': { loudness_step_ms: 1000, loudness: [-23, -24, null, -30, -31] },
  })
  await open('/library')
  const chart = panel().querySelector('.chart')!
  // What is on air first, and what came in after it.
  expect(chart.querySelector('[role=status]')!.textContent).toBe('μέση -23,1 · στην πηγή -18,9')
  expect(chart.querySelector('path')!.getAttribute('d')!.match(/M/g)!.length).toBe(2)
  const plot = chart.querySelector('.plot')!
  await press(plot, 'ArrowRight')
  await press(plot, 'ArrowRight')
  expect(chart.querySelector('[role=status]')!.textContent).toBe('0:02 · σιωπή')
})
