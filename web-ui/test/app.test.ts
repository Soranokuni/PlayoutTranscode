import { nextTick } from 'vue'
import { expect, it, vi } from 'vitest'
import { asset, button, calls, config, FakeEvents, job, mountApp, net, open, routes, settle, status } from './helpers'
import { setView } from '../src/lib/view'
import { setLang } from '../src/i18n'
import { setApiToken } from '../src/api/auth'

const HOSTILE = '<img src=x onerror="window.__xss=1"><iframe onload="window.__xss=1">'

it('shows markup from a name, a folder or ffmpeg as text, on every page', async () => {
  await mountApp({
    'GET /api/assets': [asset(1, { display_name: HOSTILE, virtual_folder: `/${HOSTILE}`, current_path: `D:\\${HOSTILE}`, status: HOSTILE })],
    'GET /api/jobs': [
      job(1, 'Failed', { input_path: HOSTILE, error: HOSTILE, error_category: HOSTILE, stderr_log: [HOSTILE] }),
      job(2, 'Processing', { input_path: HOSTILE, phase: HOSTILE, encode_bitrate: HOSTILE, profile: HOSTILE, source_frame_count: 1 }),
      job(3, 'Pending', { input_path: HOSTILE, current_stage: HOSTILE }),
      job(4, 'Completed', { input_path: HOSTILE, finished_at: '2026-01-01T00:00:00Z' }),
    ],
    'GET /api/service/status': status({ state: 'stopped', start_error: HOSTILE }),
    'GET /api/logs': { lines: [{ seq: 1, text: HOSTILE }], next: 1, dropped: false },
    'POST /api/jobs/job-1/retry': () => ({ status: 409, body: { error: HOSTILE } }),
    'GET /api/config': config({ paths: { watch_folder: HOSTILE, target_folder: HOSTILE, input_folders: [{ path: HOSTILE }] } }),
  })
  const clean = () => {
    expect(document.querySelectorAll('img, iframe').length).toBe(0)
    expect((window as { __xss?: number }).__xss).toBeUndefined()
  }
  expect(document.body.textContent).toContain(HOSTILE)
  clean()
  await open('/queue')
  button(`Ξαναδοκίμασε το «${HOSTILE}»`).click()
  await settle()
  expect(document.querySelector('.toast')?.textContent).toContain(HOSTILE)
  await open('/library')
  button('Στον κάδο').click()
  await settle()
  expect(document.querySelector('.dialog h2')?.textContent).toContain(HOSTILE)
  clean()
  button('Άκυρο').click()
  for (const section of ['folders', 'quality', 'service', 'look', 'log']) {
    await open(`/settings/${section}`)
    clean()
  }
  expect(document.body.textContent).toContain(HOSTILE)
})

it('deletes the clip that was asked about, though the list changed in between', async () => {
  await mountApp({
    'GET /api/assets': [asset(1), asset(2)],
    'DELETE /api/assets/uuid-1/purge': { media_removed: false },
    'GET /api/assets/uuid-1': () => ({ status: 404 }),
    'GET /api/assets/uuid-3': asset(3),
  })
  setView('list')
  await open('/library')
  const row = [...document.querySelectorAll('tbody tr')].find((r) => r.textContent?.includes('clip 1'))!
  button('Διαγραφή…', row).click()
  await settle()
  expect(document.querySelector('.dialog h2')?.textContent).toContain('clip 1')
  // Never the button that deletes, and never the file unless it is ticked.
  expect(document.activeElement?.textContent?.trim()).toBe('Άκυρο')
  expect(document.querySelector<HTMLInputElement>('.dialog input')!.checked).toBe(false)

  FakeEvents.last.say('assets_changed', { uuid: 'uuid-3' })
  await settle()
  expect(document.querySelector('.dialog h2')?.textContent).toContain('clip 1')
  button('Σβήσ’ το οριστικά').click()
  await settle()
  const sent = calls.filter((c) => c.method === 'DELETE')
  expect(sent.map((c) => c.path)).toEqual(['/api/assets/uuid-1/purge?delete_file=false'])
  expect(sent[0]!.headers.get('X-Confirm-Destructive')).toBe('yes')
  expect(document.querySelector('tbody')?.textContent).not.toContain('clip 1')
})

it('deletes once on a double click, and says so when the file stays', async () => {
  await mountApp({ 'GET /api/assets': [asset(1)], 'DELETE /api/assets/uuid-1/purge': { media_removed: false } })
  await open('/library')
  button('Διαγραφή…').click()
  await settle()
  const file = document.querySelector<HTMLInputElement>('.dialog input')!
  file.click()
  await settle()
  net.delay = 5
  const go = [...document.querySelectorAll<HTMLButtonElement>('.dialog button')].at(-1)!
  go.click()
  go.click()
  await vi.waitFor(() => expect(document.querySelector('.toasts')?.textContent).toContain('το αρχείο έμεινε'), 3000)
  expect(calls.filter((c) => c.method === 'DELETE').map((c) => c.path)).toEqual(['/api/assets/uuid-1/purge?delete_file=true'])
})

it('asks for the key on a 401, says when it is wrong, and opens with the right one', async () => {
  await open('/library')
  let good = false
  const guarded = (body: unknown) => (init: RequestInit) =>
    new Headers(init.headers).get('X-Api-Token') === 'right-key' ? ((good = true), { body }) : { status: 401 }
  await mountApp({
    'GET /api/config': guarded(config()),
    'GET /api/jobs': guarded([]),
    'GET /api/stats': guarded({}),
    'GET /api/service/status': guarded(status()),
    'GET /api/assets': guarded([asset(1)]),
  })
  const type = async (value: string) => {
    const input = document.querySelector<HTMLInputElement>('input[type=password]')!
    input.value = value
    input.dispatchEvent(new Event('input'))
    await settle()
    document.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
    await settle()
  }
  await type('wrong')
  expect(document.querySelector('[role=alert]')?.textContent).toContain('δεν δέχτηκε')
  expect(document.querySelector<HTMLInputElement>('input[type=password]')!.value).toBe('wrong')
  // Over a network: the form is off the page before the settings are read.
  net.delay = 5
  await type('right-key')
  expect(good).toBe(true)
  await vi.waitFor(() => expect(document.body.textContent).toContain('clip 1'), 3000)
  expect(document.querySelector('input[type=password]')).toBeNull()
  expect(document.body.textContent).toContain('clip 1')
  // The key travels in a header. Only the event stream, which cannot send one,
  // has it in its address.
  expect(calls.every((c) => !c.path.includes('right-key'))).toBe(true)
  expect(document.body.innerHTML).not.toContain('right-key')
  setApiToken('')
})

it('keeps unsaved settings when the key stops working', async () => {
  location.hash = '#/settings/quality'
  await mountApp()
  const slider = document.querySelector<HTMLInputElement>('input[type=range], input[type=number]')!
  slider.value = '19'
  slider.dispatchEvent(new Event('input', { bubbles: true }))
  slider.dispatchEvent(new Event('change', { bubbles: true }))
  await settle()
  expect(document.body.textContent).toContain('Έχεις αλλαγές που δεν σώθηκαν')
  const before = { ...routes }
  for (const k of Object.keys(routes)) routes[k] = () => ({ status: 401 })
  FakeEvents.last.say('resync')
  await vi.waitFor(() => expect(document.querySelector('input[type=password]')).toBeTruthy(), 3000)
  Object.assign(routes, before)
  const input = document.querySelector<HTMLInputElement>('input[type=password]')!
  input.value = 'new'
  input.dispatchEvent(new Event('input'))
  await settle()
  document.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
  await vi.waitFor(() => expect(document.body.textContent).toContain('Έχεις αλλαγές που δεν σώθηκαν'), 3000)
  setApiToken('')
})

it('says that the service is gone, and recovers when it is back', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval'] })
  try {
    const down = () => Promise.reject(new TypeError('Failed to fetch'))
    const mounted = mountApp({ 'GET /api/jobs': [job(1, 'Pending')] })
    await vi.advanceTimersByTimeAsync(100)
    await mounted
    vi.spyOn(console, 'error').mockImplementation(() => {})
    const before = { ...routes }
    for (const k of Object.keys(routes)) routes[k] = down
    FakeEvents.last.onerror?.()
    await vi.advanceTimersByTimeAsync(2500)
    expect(document.querySelector('.notice')?.textContent).toContain('δεν απαντά')
    expect(document.body.textContent).toContain('1.mov')

    Object.assign(routes, before, { 'GET /api/jobs': [job(2, 'Pending')] })
    await vi.advanceTimersByTimeAsync(5000)
    FakeEvents.last.onopen?.()
    FakeEvents.last.say('connected')
    await vi.advanceTimersByTimeAsync(100)
    expect(document.querySelector('.notice')).toBeNull()
    expect(document.body.textContent).toContain('2.mov')
    expect(document.body.textContent).not.toContain('1.mov')
  } finally {
    vi.useRealTimers()
  }
})

it('does nothing while nobody sees it, and catches up afterwards', async () => {
  await mountApp()
  FakeEvents.last.say('connected')
  await settle()
  vi.useFakeTimers({ toFake: ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval'] })
  const see = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
  try {
    const stream = FakeEvents.last
    document.dispatchEvent(new Event('visibilitychange'))
    calls.length = 0
    await vi.advanceTimersByTimeAsync(120_000)
    expect(calls).toEqual([])
    expect(stream.closed).toBe(true)
    see.mockReturnValue('visible')
    document.dispatchEvent(new Event('visibilitychange'))
    expect(FakeEvents.last).not.toBe(stream)
    FakeEvents.last.say('connected')
    await vi.advanceTimersByTimeAsync(10)
    expect(calls.map((c) => c.path)).toContain('/api/jobs')
    // It may be another run of the service, with settings that waited for it.
    expect(calls.map((c) => c.path)).toContain('/api/config')
  } finally {
    vi.useRealTimers()
  }
})

it('keeps its stream over a short look at another tab', async () => {
  await mountApp()
  vi.useFakeTimers({ toFake: ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval'] })
  const see = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
  try {
    const streams = FakeEvents.all.length
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(3000)
    see.mockReturnValue('visible')
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(60_000)
    expect(FakeEvents.all.length).toBe(streams)
    expect(FakeEvents.last.closed).toBe(false)
  } finally {
    vi.useRealTimers()
  }
})

it('shows a pause of another tab, and an unknown failure code as it is', async () => {
  await mountApp({ 'GET /api/jobs': [job(1, 'Failed', { error_category: 'brand_new_code' })] })
  expect(document.body.textContent).toContain('brand_new_code')
  routes['GET /api/service/status'] = status({ queue: { paused: true, paused_since: null, waiting: 0 } })
  FakeEvents.last.say('queue')
  await settle()
  expect(document.querySelector('.notice')?.textContent).toContain('σε παύση')
  expect(button('Συνέχισε')).toBeTruthy()
})

it('keeps the focus in the list when a row goes away', async () => {
  await mountApp({
    'GET /api/jobs': [job(1, 'Pending'), job(2, 'Pending'), job(3, 'Pending')],
    'GET /api/queue': { order: ['job-1', 'job-2', 'job-3'] },
    'POST /api/jobs/job-2/cancel': { success: true },
    'GET /api/assets': [asset(1), asset(2)],
    'POST /api/assets/uuid-2/trash': { success: true },
    'GET /api/assets/uuid-2': () => ({ status: 404 }),
  })
  await open('/queue')
  const cancel = button('Βγάλε το «2.mov» από την ουρά')
  cancel.focus()
  cancel.click()
  FakeEvents.last.say('job_removed', { ids: ['job-2'] })
  await settle()
  expect(document.activeElement).toBe(button('Βγάλε το «3.mov» από την ουρά'))

  setView('list')
  await open('/library')
  const row = [...document.querySelectorAll('tbody tr')].find((r) => r.textContent?.includes('clip 2'))!
  const bin = button('Στον κάδο', row)
  bin.focus()
  bin.click()
  await settle()
  button('Στον κάδο', document.querySelector('.dialog')!).click()
  await settle()
  expect(document.querySelector('tbody')?.textContent).not.toContain('clip 2')
  expect(document.activeElement).toBe(button('Στον κάδο', document.querySelector('tbody tr')!))
})

it('changes language at once, without asking the service for anything', async () => {
  await mountApp()
  calls.length = 0
  button('EN').click()
  await settle()
  expect(document.querySelector('nav')?.textContent).toContain('Settings')
  expect(document.title).toBe('Media ingest')
  expect(calls).toEqual([])
  setLang('el')
})

it('starts with the folders on a first run, but not when the service is only silent', async () => {
  await mountApp({ 'GET /api/config': () => ({ status: 503 }) })
  expect(document.body.textContent).toContain('Φορτώνουν')
  expect(document.body.textContent).not.toContain('Πρώτη εκκίνηση')
})

it('restarts only after the old run has stopped', async () => {
  let state = 'running'
  const order: string[] = []
  await mountApp({
    'GET /api/service/status': () => ({ body: status({ state, running: state === 'running', restart_required: true }) }),
    'POST /api/service/stop': () => {
      order.push('stop')
      state = 'stopping'
      setTimeout(() => (state = 'stopped'), 300)
      return { body: { success: true } }
    },
    'POST /api/service/start': () => {
      order.push(`start while ${state}`)
      state = 'running'
      return { body: { success: true } }
    },
  })
  button('Επανεκκίνηση').click()
  await settle()
  button('Επανεκκίνηση', document.querySelector('.dialog')!).click()
  await vi.waitFor(() => expect(order).toEqual(['stop', 'start while stopped']), 3000)
  await vi.waitFor(() => expect(document.querySelector('.dialog')).toBeNull())
})

const three = () => [1, 2, 3].map((n) => job(n, 'Pending', { created_at: `2026-01-01T00:00:0${n}Z` }))
const placed = () => [...document.querySelectorAll<HTMLElement>('[data-place]')].map((r) => r.dataset.place)
const key = async (el: Element, name: string) => {
  el.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true }))
  await nextTick()
}

it('moves a waiting job with the keys, one request after the other', async () => {
  let order = ['job-1', 'job-2', 'job-3']
  await mountApp({
    'GET /api/jobs': three(),
    'GET /api/queue': () => ({ body: { order } }),
    'PUT /api/v2/jobs/job-3/place': (init: RequestInit) => {
      const { before } = JSON.parse(String(init.body))
      order = order.filter((x) => x !== 'job-3')
      order.splice(order.indexOf(before), 0, 'job-3')
      return { body: { success: true, order } }
    },
  })
  await open('/queue')
  await vi.waitFor(() => expect(placed()).toEqual(['job-1', 'job-2', 'job-3']))
  const handle = () => button('Άλλαξε σειρά στο «3.mov»')
  handle().focus()
  await key(handle(), 'ArrowUp')
  // Seen at once, and the focus goes along.
  expect(placed()).toEqual(['job-1', 'job-3', 'job-2'])
  expect(document.activeElement).toBe(handle())
  await key(handle(), 'ArrowUp')
  await key(handle(), 'ArrowUp')
  await settle()
  expect(placed()).toEqual(['job-3', 'job-1', 'job-2'])
  expect(calls.filter((c) => c.path.endsWith('/place')).map((c) => JSON.parse(c.body))).toEqual([{ before: 'job-2' }, { before: 'job-1' }])
  expect(document.querySelector('.queue [role=status]')?.textContent).toContain('θέση 1 από 3')
})

it('goes back to the order of the service when a move is refused', async () => {
  await mountApp({
    'GET /api/jobs': three(),
    // The page still shows what it had: job-1 has just started.
    'GET /api/queue': { order: ['job-2', 'job-3'] },
    'PUT /api/v2/jobs/job-3/place': () => ({ status: 409, body: { error: 'not_waiting', order: ['job-2', 'job-3'] } }),
  })
  await open('/queue')
  await vi.waitFor(() => expect(placed()).toEqual(['job-2', 'job-3', 'job-1']))
  button('Βάλε πρώτο στη σειρά το «3.mov»').click()
  await settle()
  expect(document.querySelector('.toasts')?.textContent).toContain('Δεν περιμένει πια')
  expect(placed()).toEqual(['job-2', 'job-3', 'job-1'])
})

it('shows the order another page gave the queue', async () => {
  await mountApp({ 'GET /api/jobs': three(), 'GET /api/queue': { order: ['job-1', 'job-2', 'job-3'] } })
  await open('/queue')
  routes['GET /api/queue'] = { order: ['job-3', 'job-1', 'job-2'] }
  FakeEvents.last.say('queue', {})
  await vi.waitFor(() => expect(placed()).toEqual(['job-3', 'job-1', 'job-2']))
})

it('puts a move back that got no answer, and ends a drag whose job has started', async () => {
  const waiting = [job(1, 'Pending'), job(2, 'Pending'), job(3, 'Pending')]
  await mountApp({
    'GET /api/jobs': waiting,
    'GET /api/queue': { order: ['job-1', 'job-2', 'job-3'] },
    'PUT /api/v2/jobs/job-3/place': () => ({ status: 503, body: { error: 'busy' } }),
  })
  await open('/queue')
  await vi.waitFor(() => expect(placed()).toEqual(['job-1', 'job-2', 'job-3']))
  button('Βάλε πρώτο στη σειρά το «3.mov»').click()
  await nextTick()
  expect(placed()).toEqual(['job-3', 'job-1', 'job-2'])
  await vi.waitFor(() => expect(placed()).toEqual(['job-1', 'job-2', 'job-3']))

  const handle = button('Άλλαξε σειρά στο «1.mov»')
  handle.setPointerCapture = () => undefined
  handle.dispatchEvent(new PointerEvent('pointerdown', { button: 0, bubbles: true }))
  await nextTick()
  expect(document.querySelector('.dragged')).not.toBeNull()
  FakeEvents.last.say('job_update', { job: { ...waiting[0], state: 'Processing' } })
  await vi.waitFor(() => expect(placed()).toEqual(['job-2', 'job-3']))
  await settle()
  expect(document.querySelector('.dragged')).toBeNull()
  // Esc is free again for the rest of the page.
  const esc = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
  document.body.dispatchEvent(esc)
  expect(esc.defaultPrevented).toBe(false)
  expect(calls.filter((c) => c.path.endsWith('/place')).length).toBe(1)
})
