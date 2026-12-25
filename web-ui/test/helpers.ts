import { createApp, nextTick, type App as VueApp } from 'vue'
import { afterEach, vi } from 'vitest'
import { setView } from '../src/lib/view'

export type Reply = { status?: number; body?: unknown; headers?: Record<string, string> }
export type Routes = Record<string, unknown | ((init: RequestInit, url: URL) => Reply | Promise<Reply>)>
export const calls: { method: string; path: string; headers: Headers; body: string }[] = []

/** `EventSource` that the test drives. */
export class FakeEvents extends EventTarget {
  static all: FakeEvents[] = []
  onopen: (() => void) | null = null
  onerror: (() => void) | null = null
  closed = false
  constructor(public url: string) {
    super()
    FakeEvents.all.push(this)
  }
  close() {
    this.closed = true
  }
  say(event: string, data: unknown = {}) {
    this.dispatchEvent(new MessageEvent(event, { data: JSON.stringify(data) }))
  }
  static get last() {
    return FakeEvents.all[FakeEvents.all.length - 1]!
  }
}

export const config = (over = {}) => ({
  paths: { watch_folder: 'D:\\in', target_folder: 'D:\\out', input_folders: [] },
  encoding: { preset: 'medium', ffmpeg_threads: 0, cpu_cores: 0, audio_codec: 'aac', audio_bitrate: '320k', tune: 'film' },
  profiles: { a: { crf: 22 }, b: { crf: 21 }, c: { crf: 18 } },
  ingestion: { settle_secs: 5, poll_secs: 10, max_concurrency: 2, stable_polls_min: 2 },
  initialized: true,
  ...over,
})
export const status = (over = {}) => ({
  running: true, state: 'running', restart_required: false, queue: { paused: false, paused_since: null, waiting: 0 }, ...over,
})
export const asset = (n: number, over = {}) => ({
  uuid: `uuid-${n}`, current_path: `D:\\out\\${n}.mp4`, duration_ms: 1000, trim_in_ms: 0, trim_out_ms: 1000,
  rating: '', status: 'ready', display_name: `clip ${n}`, virtual_folder: '/', ...over,
})
export const job = (n: number, state: string, over = {}) => ({
  id: `job-${n}`, input_path: `D:\\in\\${n}.mov`, profile: 'A', state, progress: 0, current_stage: '', duration_secs: 0,
  created_at: '2026-01-01T00:00:00Z', source_frame_count: 0, current_frame: 0, encode_fps: 0, encode_bitrate: '',
  encode_speed: '', current_time_ms: 0, duration_ms: 0, ...over,
})

export const overview = (over = {}) => ({
  target: { free_bytes: 1.4e12, total_bytes: 8e12 },
  watch: { free_bytes: 1.4e12, total_bytes: 8e12, same_volume: true },
  fill: { bytes: 1, days: 5, per_day: 1, days_left: 23 },
  bin: { assets: 0, bytes: 0 },
  hours: [{ start: '2026-01-01T10:00:00Z', media_ms: 0, work_ms: 0, speed: null }],
  ...over,
})

export const routes: Routes = {}
/** How long the service takes for each answer, in milliseconds. */
export const net = { delay: 0 }
let app: VueApp | null = null

export async function mountApp(over: Routes = {}) {
  Object.assign(routes, {
    'GET /api/health': { status: 'ok', version: '1', service_running: true, uptime_ms: 1 },
    'GET /api/jobs': [],
    'GET /api/v2/recycle-bin/replaced': { hours: 24, kept: [] },
    'GET /api/service/status': status(),
    'GET /api/toolchain': { ffmpeg_found: true, ffprobe_found: true },
    'GET /api/watchfolder': { watch_folder: 'D:\\in', target_folder: 'D:\\out' },
    'GET /api/config': config(),
    'GET /api/assets': [],
    'GET /api/queue': { order: [] },
    'GET /api/stats': {},
    'GET /api/v2/overview': overview(),
    'GET /api/download/status': { status: 'idle' },
    ...over,
  })
  vi.stubGlobal('EventSource', FakeEvents)
  vi.stubGlobal('fetch', async (input: string, init: RequestInit = {}) => {
    const url = new URL(input, 'http://localhost')
    const method = init.method ?? 'GET'
    calls.push({ method, path: url.pathname + url.search, headers: new Headers(init.headers), body: String(init.body ?? '') })
    if (net.delay) await new Promise((r) => setTimeout(r, net.delay))
    const route = routes[`${method} ${url.pathname}`]
    if (route === undefined) return new Response('{"error":"no such route"}', { status: 404 })
    const r: Reply = typeof route === 'function' ? await route(init, url) : { body: route }
    return new Response(JSON.stringify(r.body ?? {}), { status: r.status ?? 200, headers: r.headers })
  })
  const { default: App } = await import('../src/App.vue')
  const root = document.createElement('div')
  document.body.append(root)
  app = createApp(App)
  app.mount(root)
  await settle()
  return root
}

export async function open(hash: string) {
  location.hash = hash
  window.dispatchEvent(new Event('hashchange'))
  await settle()
}

export async function settle() {
  for (let i = 0; i < 12; i++) await new Promise((r) => setTimeout(r, 0))
  await nextTick()
}

export function button(name: string, within: ParentNode = document): HTMLButtonElement {
  const all = [...within.querySelectorAll('button')]
  const found = all.find((b) => (b.getAttribute('aria-label') ?? b.textContent ?? '').trim() === name)
  if (!found) throw new Error(`No button "${name}" among: ${all.map((b) => b.getAttribute('aria-label') ?? b.textContent?.trim()).join(' | ')}`)
  return found
}

afterEach(() => {
  app?.unmount()
  app = null
  document.body.innerHTML = ''
  calls.length = 0
  net.delay = 0
  FakeEvents.all.length = 0
  for (const k of Object.keys(routes)) delete routes[k]
  location.hash = ''
  window.dispatchEvent(new Event('hashchange'))
  localStorage.clear()
  setView('cards')
  sessionStorage.clear()
  vi.unstubAllGlobals()
})
