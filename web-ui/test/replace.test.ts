import { nextTick } from 'vue'
import { expect, it } from 'vitest'
import { FakeEvents, asset, button, calls, job, mountApp, open, routes, settle } from './helpers'

const clip = (n: number, over = {}) => asset(n, { duration_ms: 60_000, trim_out_ms: 60_000, fps_num: 25, fps_den: 1, ...over })
const side = (over = {}) => ({
  duration_ms: 60_000, fps_num: 25, fps_den: 1, rating: 'NONE', tp: 'None', status: 'ready', current_path: 'D:\\out\\1.mp4', file_present: true, ...over,
})
const fits = { fits: true, whole_file: false, in_ms: 5000, out_ms: 40_000, after_in_ms: 5000, after_out_ms: 40_000, can_clamp: true }
const plan = (over = {}) => ({
  applied: false, seen: 'abc', old: side(), new: side({ duration_ms: 50_000, current_path: 'D:\\out\\2.mp4' }), trim: fits, subclips: [], also_on_old_file: [], replaced_at: null, ...over,
})
const REPLACE = 'POST /api/v2/assets/uuid-1/replace'
const standing = (possible: boolean, reason: string | null = null) => ({
  enabled: true,
  replacement: { asset_uuid: 'uuid-1', old_uuid: 'uuid-2', replaced_at: new Date(Date.now() - 3 * 3.6e6).toISOString(), undo: { possible, reason } },
})
const detail = () => document.querySelector<HTMLElement>('.library > .detail')!
const dialog = () => document.querySelector<HTMLElement>('.dialog')
const sent = (path: string) => calls.filter((c) => c.path === path && c.method === 'POST').map((c) => JSON.parse(c.body || '{}'))

async function library(over = {}) {
  await mountApp({
    'GET /api/assets': [clip(1), clip(2), clip(3, { status: 'error' }), clip(4), clip(5, { parent_uuid: 'uuid-4' })],
    'GET /api/jobs': [job(2, 'Completed', { uuid: 'uuid-2', finished_at: new Date().toISOString() }), job(9, 'Processing')],
    'GET /api/v2/assets/uuid-1/replace': { enabled: true, replacement: null },
    'POST /api/v2/in-use/check': { known: true, truncated: false, used: [] },
    [REPLACE]: plan(),
    ...over,
  })
  await open('/library')
}
async function compared(over = {}) {
  await library(over)
  button('Αντικατάσταση αρχείου…', detail()).click()
  await settle()
  dialog()!.querySelector<HTMLElement>('.choices button')!.click()
  await settle()
}

it('offers it only where the service does', async () => {
  await library({ 'GET /api/v2/assets/uuid-1/replace': { enabled: false, replacement: null } })
  expect(detail().textContent).not.toContain('Αντικατάσταση')
  document.querySelector('[data-clip]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 5, clientY: 5 }))
  await settle()
  expect([...document.querySelectorAll('[role=menuitem]')].map((x) => x.textContent?.trim())).toEqual(['Στον κάδο'])
})

it('offers full-length files that are ready, and shows what is sent', async () => {
  await library()
  const card = document.querySelector<HTMLElement>('[data-clip="uuid-1"]')!
  card.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 5, clientY: 5 }))
  await settle()
  ;(document.activeElement as HTMLElement).click()
  await settle()
  // Not itself, not one that failed, no sub-clip and nothing that has one.
  const names = [...dialog()!.querySelectorAll('.choices b')].map((b) => b.textContent)
  expect(names).toEqual(['clip 2'])
  expect(dialog()!.textContent).toContain('Τώρα ετοιμάζεται 1.')
  dialog()!.querySelector<HTMLElement>('.choices button')!.click()
  await settle()
  expect(sent('/api/v2/assets/uuid-1/replace')).toEqual([{ with_uuid: 'uuid-2', dry_run: true }])
  expect(dialog()!.querySelector('.checks')!.textContent).toContain('0:05 ως 0:40')
  expect(document.activeElement?.textContent).toContain('Άκυρο')

  routes['GET /api/assets/uuid-1'] = clip(1, { current_path: 'D:\\out\\2.mp4' })
  routes['GET /api/assets/uuid-2'] = () => ({ status: 404 })
  button('Αντικατάσταση', dialog()!).click()
  await settle()
  expect(sent('/api/v2/assets/uuid-1/replace')[1]).toEqual({ with_uuid: 'uuid-2', seen: 'abc', old_name: 'clip 1 (πριν την αντικατάσταση)' })
  expect(dialog()).toBeNull()
  expect(document.querySelector('.toasts')!.textContent).toContain('Αντικαταστάθηκε')
  expect(document.querySelector('[data-clip="uuid-2"]')).toBeNull()
})

it('never picks for the person when the trim does not fit', async () => {
  await compared({ [REPLACE]: plan({ trim: { ...fits, fits: false, out_ms: 55_000, after_in_ms: null, after_out_ms: null } }) })
  expect(dialog()!.textContent).toContain('τελειώνει στο 0:55, το νέο αρχείο στο 0:50')
  expect(button('Αντικατάσταση', dialog()!).disabled).toBe(true)
  const [clamp, reset] = [...dialog()!.querySelectorAll<HTMLInputElement>('input[type=radio]')]
  expect([clamp!.checked, reset!.checked]).toEqual([false, false])
  clamp!.click()
  await nextTick()
  button('Αντικατάσταση', dialog()!).click()
  await settle()
  expect(sent('/api/v2/assets/uuid-1/replace')[1]).toMatchObject({ seen: 'abc', if_trim_does_not_fit: 'clamp' })
})

it('leaves out what would keep less than a frame', async () => {
  await compared({ [REPLACE]: plan({ trim: { ...fits, fits: false, in_ms: 50_000, out_ms: 55_000, after_in_ms: null, after_out_ms: null, can_clamp: false } }) })
  expect([...dialog()!.querySelectorAll<HTMLInputElement>('input[type=radio]')].map((x) => x.value)).toEqual(['reset'])
})

it('says what differs, and which part stops playing', async () => {
  const sub = (n: number, ok: boolean, in_bin = false) => ({
    uuid: `s${n}`, display_name: `part ${n}`, in_ms: 1000, out_ms: ok ? 9000 : 58_000, fits: ok, after_in_ms: ok ? 1000 : null, after_out_ms: ok ? 9000 : null, in_bin,
  })
  await compared({
    [REPLACE]: plan({
      old: side({ rating: 'K||show', tp: 'None' }),
      new: side({ duration_ms: 50_000, rating: '16', tp: 'TP', fps_num: 30_000, fps_den: 1001 }),
      subclips: [sub(1, true), sub(2, false), sub(3, false, true)],
    }),
    'POST /api/v2/in-use/check': { known: true, truncated: false, used: [{ uuid: 'uuid-1' }] },
  })
  const lines = [...dialog()!.querySelectorAll('.checks li')].map((x) => x.textContent!.trim())
  expect(lines).toEqual([
    'Το trim χωράει0:05 ως 0:40', 'Sub-clip «part 1»0:01 ως 0:09', 'Sub-clip «part 2»0:01 ως 0:58 · δεν χωράει',
    'Το νέο αρχείο είχε 16 + TP. Μένει το K του κλιπ.', 'Αλλάζουν τα καρέ ανά δευτερόλεπτο25 → 29,97 fps',
  ])
  expect(dialog()!.textContent).toContain('Το «part 2» θα σταματήσει να παίζει.')
  expect(dialog()!.textContent).toContain('Ο Aether το έχει στο πρόγραμμα.')
  expect(button('Αντικατάσταση, θα το ξανακόψω', dialog()!).disabled).toBe(false)
})

it('has no line for marks that nobody gave', async () => {
  await compared({ [REPLACE]: plan({ old: side({ rating: '12' }) }) })
  expect(dialog()!.querySelectorAll('.checks li').length).toBe(1)
})

it('shows it again when something changed meanwhile', async () => {
  await compared()
  routes[REPLACE] = (init: RequestInit) =>
    JSON.parse(String(init.body)).dry_run ? { body: plan({ seen: 'def' }) } : { status: 409, body: { error: 'changed' } }
  button('Αντικατάσταση', dialog()!).click()
  await settle()
  expect(document.querySelector('.toasts')!.textContent).toContain('Κάτι άλλαξε στο μεταξύ')
  button('Αντικατάσταση', dialog()!).click()
  await settle()
  expect(sent('/api/v2/assets/uuid-1/replace').map((b) => b.seen)).toEqual([undefined, 'abc', undefined, 'def', undefined])
})

it('goes back, while it can', async () => {
  await library({
    'GET /api/v2/assets/uuid-1/replace': standing(true),
    'POST /api/v2/assets/uuid-1/replace/undo': { applied: true, asset_uuid: 'uuid-1', back_uuid: 'uuid-2', now: side({ current_path: 'D:\\out\\new.mp4' }), after: side({ current_path: 'D:\\out\\old.mp4' }) },
    'GET /api/assets/uuid-1': clip(1),
  })
  button('Αναίρεση', detail()).click()
  await settle()
  expect([...dialog()!.querySelectorAll('.files b')].map((b) => b.textContent)).toEqual(['new.mp4', 'old.mp4'])
  button('Φέρ’ το πίσω', dialog()!).click()
  await settle()
  expect(sent('/api/v2/assets/uuid-1/replace/undo')).toEqual([{ dry_run: true }, {}])
  expect(dialog()).toBeNull()
})

it('says why it cannot go back', async () => {
  await library({ 'GET /api/v2/assets/uuid-1/replace': standing(false, 'changed_since') })
  expect(detail().textContent).toContain('Δεν αναιρείται πια: άλλαξε κάτι από τότε')
  expect([...detail().querySelectorAll('button')].some((b) => b.textContent?.trim() === 'Αναίρεση')).toBe(false)
  expect(button('Δες το παλιό', detail())).toBeTruthy()
})

const binned = (n: number) => clip(n, { deleted_at: '2026-01-01T00:00:00Z', original_virtual_folder: '/' })
const inBin = {
  'GET /api/assets': [],
  'GET /api/recycle-bin': () => ({ body: [binned(2), binned(3)], headers: { 'X-Total-Count': '2' } }),
  'GET /api/v2/recycle-bin/replaced': { hours: 24, kept: [{ uuid: 'uuid-2', replaced_at: new Date(Date.now() - 3 * 3.6e6).toISOString() }] },
  'GET /api/v2/assets/uuid-2/replace': standing(true),
}

it('deletes the old file only after a clear yes', async () => {
  await library({ ...inBin, 'DELETE /api/assets/uuid-2/purge': { media_removed: true, warnings: [] } })
  await open('/library/bin/uuid-2')
  expect(detail().textContent).toContain('Το παλιό αρχείο μιας αντικατάστασης.')
  expect(button('Αναίρεση αντικατάστασης', detail())).toBeTruthy()
  button('Διαγραφή…', detail()).click()
  await settle()
  const yes = button('Σβήσ’ το οριστικά', dialog()!)
  expect(dialog()!.textContent).toContain('Αντικαταστάθηκε πριν από 3 ώρες.')
  expect(yes.disabled).toBe(true)
  const [file, sure] = [...dialog()!.querySelectorAll<HTMLInputElement>('input[type=checkbox]')]
  file!.click()
  await nextTick()
  expect(yes.disabled).toBe(true)
  sure!.click()
  await nextTick()
  yes.click()
  await settle()
  expect(calls.find((c) => c.method === 'DELETE')!.path).toBe('/api/assets/uuid-2/purge?delete_file=true&only_binned=true&confirm_replaced=true')
})

it('has nothing to empty when only that is in the bin', async () => {
  await library({ ...inBin, 'GET /api/recycle-bin': () => ({ body: [binned(2)], headers: { 'X-Total-Count': '1' } }) })
  await open('/library/bin')
  button('Άδειασε τον κάδο…').click()
  await settle()
  expect(dialog()!.textContent).toContain('Δεν σβήνεται τίποτα')
  expect(button('Σβήσ’ τα οριστικά', dialog()!).disabled).toBe(true)
})

it('leaves it in the bin when that is emptied', async () => {
  await library({ ...inBin, 'DELETE /api/assets/uuid-3/purge': { media_removed: true, warnings: [] } })
  await open('/library/bin')
  expect(document.querySelector('.library')!.textContent).toContain('Άδειασε')
  button('Άδειασε τον κάδο…').click()
  await settle()
  expect(dialog()!.textContent).toContain('1 μένει στον κάδο.')
  expect(dialog()!.querySelector('h2')!.textContent).toContain('1 κλιπ')
  button('Σβήσ’ τα οριστικά', dialog()!).click()
  await settle()
  expect(calls.filter((c) => c.method === 'DELETE').map((c) => c.path)).toEqual(['/api/assets/uuid-3/purge?delete_file=true&only_binned=true'])
})


it('deletes nothing before it knows what has to stay', async () => {
  await library({ ...inBin, 'GET /api/v2/recycle-bin/replaced': () => ({ status: 504, body: { error: 'timeout' } }) })
  await open('/library/bin/uuid-2')
  button('Διαγραφή…', detail()).click()
  await settle()
  expect(button('Σβήσ’ το οριστικά', dialog()!).disabled).toBe(true)
  expect(dialog()!.textContent).toContain('Δεν σβήνω τίποτα πριν μάθω.')
  routes['GET /api/v2/recycle-bin/replaced'] = inBin['GET /api/v2/recycle-bin/replaced']
  button('Δοκίμασε ξανά', dialog()!).click()
  await settle()
  expect(dialog()!.textContent).toContain('Αντικαταστάθηκε πριν από 3 ώρες.')
  expect(button('Σβήσ’ το οριστικά', dialog()!).disabled).toBe(true)
  expect(calls.some((c) => c.method === 'DELETE')).toBe(false)
})

it('asks again when the service knows of a replacement that the page did not', async () => {
  await library({
    ...inBin,
    'GET /api/v2/recycle-bin/replaced': { hours: 24, kept: [] },
    'DELETE /api/assets/uuid-2/purge': (_: RequestInit, url: URL) =>
      url.searchParams.has('confirm_replaced') ? { body: { media_removed: false, warnings: [] } } : { status: 409, body: { error: 'recently_replaced' } },
  })
  await open('/library/bin/uuid-2')
  button('Διαγραφή…', detail()).click()
  await settle()
  button('Σβήσ’ το οριστικά', dialog()!).click()
  await settle()
  const yes = button('Σβήσ’ το οριστικά', dialog()!)
  expect(yes.disabled).toBe(true)
  ;[...dialog()!.querySelectorAll<HTMLInputElement>('input[type=checkbox]')].at(-1)!.click()
  await nextTick()
  yes.click()
  await settle()
  expect(dialog()).toBeNull()
  expect(calls.filter((c) => c.method === 'DELETE').at(-1)!.path).toContain('confirm_replaced=true')
})

it('warns only about the clips that go', async () => {
  await library({ ...inBin, 'POST /api/v2/in-use/check': { known: true, truncated: false, used: [{ uuid: 'uuid-2', by_uuid: 'uuid-1', display_name: 'clip 1', client: 'aether', at: '2026-01-01T00:00:00Z', fresh: true }] } })
  await open('/library/bin')
  button('Άδειασε τον κάδο…').click()
  await settle()
  expect(dialog()!.textContent).toContain('1 μένει στον κάδο.')
  expect(dialog()!.textContent).not.toContain('Ο Aether το έχει στο πρόγραμμα')
})

it('says when Aether has not told what it plays', async () => {
  await compared({ 'POST /api/v2/in-use/check': { known: false, truncated: false, used: [] } })
  expect(dialog()!.textContent).toContain('Δεν ξέρω αν το έχει ο Aether στο πρόγραμμα.')
})

it('does not turn an open window into another one', async () => {
  let answer = (_: unknown) => {}
  await library({
    'GET /api/v2/assets/uuid-1/replace': standing(true),
    'POST /api/v2/assets/uuid-1/replace/undo': () => new Promise((done) => (answer = done as never)),
  })
  button('Αναίρεση', detail()).click()
  await settle()
  button('Αντικατάσταση αρχείου…', detail()).click()
  await settle()
  answer({ body: { now: side(), after: side() } })
  await settle()
  expect(dialog()!.querySelector('h2')!.textContent).toBe('Με ποιο αρχείο;')
})

it('drops a cut that was made on the other film', async () => {
  await library()
  const look = async (n: number) => (document.querySelector<HTMLElement>(`[data-clip="uuid-${n}"]`)!.click(), settle())
  const out = () => [...detail().querySelectorAll<HTMLElement>('.trim button')].map((b) => b.textContent!.trim())
  detail().querySelector<HTMLElement>('.player, video')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'o', code: 'KeyO', bubbles: true }))
  await settle()
  expect(out()).toContain('Άκυρο')
  await look(2)
  await look(1)
  expect(out()).toContain('Άκυρο')
  // The panel shows another clip when it happens.
  await look(2)
  routes['GET /api/assets'] = [clip(1, { current_path: 'D:\\out\\9.mp4' }), clip(2)]
  routes['GET /api/assets/uuid-1'] = clip(1, { current_path: 'D:\\out\\9.mp4' })
  FakeEvents.last.say('assets_changed', { uuid: 'uuid-1' })
  await settle()
  await settle()
  await look(1)
  expect(out()).not.toContain('Άκυρο')
})
