/**
 * A service that is not there, for `npm run dev`.
 *
 * It holds its data in memory and answers like the real one, so that every
 * screen can be seen with data, empty, in error and with a very large library.
 * `/?mock=full|empty|error|big|first|token` picks what it plays; the token is
 * `dev`. Not part of the build.
 *
 * With `TRANSCODER_URL=http://127.0.0.1:4353 npm run dev` the page talks to a
 * real service instead.
 */
import type { IncomingMessage, ServerResponse } from 'node:http'
import type { Plugin } from 'vite'

type Json = Record<string, unknown>
type Scenario = 'full' | 'empty' | 'error' | 'big' | 'first' | 'token'
const SCENARIOS: Scenario[] = ['full', 'empty', 'error', 'big', 'first', 'token']

const uuid = (n: number) => `${n.toString(16).padStart(8, '0')}-0000-4000-8000-${n.toString(16).padStart(12, '0')}`
const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString()

function asset(n: number, over: Json = {}): Json {
  const status = n % 41 === 7 ? 'error' : n % 97 === 11 ? 'missing' : 'ready'
  const duration = 20_000 + ((n * 7919) % 5_400) * 1000
  return {
    uuid: uuid(n),
    current_path: `D:\\media\\playout\\videos\\clip_${n}.mp4`,
    duration_ms: duration,
    trim_in_ms: 0,
    trim_out_ms: duration,
    rating: ['', 'K', '8|TP|movie', '12||show', '16||documentary'][n % 5],
    fps_num: 25,
    fps_den: 1,
    status,
    display_name: `Δοκιμαστικό κλιπ ${n}`,
    virtual_folder: ['/', '/Spots', '/Ταινίες', '/Εκπομπές/Κύκλος 2'][n % 4],
    warnings: status === 'error' ? ['fps_mismatch'] : [],
    ...(status === 'ready' && n % 13 !== 6 ? {
          analysis: {
            thumb: `/api/v2/assets/${uuid(n)}/thumb?v=1`,
            filmstrip: `/api/v2/assets/${uuid(n)}/filmstrip?v=1`,
            waveform: `/api/v2/assets/${uuid(n)}/waveform?v=1`,
            black: n % 5 === 1 ? [[0, 1400]] : [],
            silence: n % 6 === 1 ? [[0, 1600], [9000, 15_000]] : [],
            freeze: [],
            ...(n % 5 === 1 ? { suggested_in_ms: 1400, suggested_out_ms: duration } : {}),
          },
          qc_report: { passed: true, findings: [] },
          loudness: { integrated_lufs: -18.9, output_lufs: -23.1 },
        } : {}),
    retry_suppressed: status === 'error',
    ...over,
  }
}

function job(n: number, state: string, over: Json = {}): Json {
  return {
    id: uuid(90_000 + n),
    input_path: `D:\\media\\incoming\\source_${n}.mov`,
    profile: 'A',
    state,
    phase: { Pending: 'queued', Processing: 'encoding', Completed: 'completed', Failed: 'failed' }[state] ?? 'cancelled',
    progress: 0,
    current_stage: 'Queued',
    duration_secs: 1500,
    created_at: ago(200 - n / 10),
    source_frame_count: 37_500,
    current_frame: 0,
    encode_fps: 0,
    encode_bitrate: '',
    encode_speed: '',
    current_time_ms: 0,
    duration_ms: 1_500_000,
    ...over,
  }
}

/** Names that would run as markup, if the page ever took them for markup. */
const HOSTILE = '<img src=x onerror="window.__xss=1"><iframe onload="window.__xss=1">'

function world(kind: Scenario) {
  const some = kind === 'full' || kind === 'error' || kind === 'token'
  const jobs: Json[] = []
  if (some || kind === 'big') {
    jobs.push(
      job(1, 'Processing', { progress: 34, encode_speed: '4.12x', encode_fps: 103, encode_bitrate: '8421kbits/s', current_stage: 'Encoding' }),
      job(2, 'Processing', { phase: 'normalizing_audio', progress: 0, duration_ms: 0, duration_secs: 0, source_frame_count: 0, attempt: 2, max_attempts: 3 }),
    )
    for (let i = 0; i < (kind === 'big' ? 200 : 4); i++) {
      jobs.push(job(10 + i, 'Pending', { current_stage: 'Waiting for a free slot', ...(i === 2 ? { priority: 'high' } : {}) }))
    }
    jobs.push(
      job(301, 'Failed', { error_category: 'probe_failure', error: 'ffprobe: moov atom not found', finished_at: ago(12), stderr_log: ['[mov,mp4] moov atom not found', HOSTILE] }),
      job(302, 'Completed', { phase: 'skipped', error_category: 'held_after_cancel', finished_at: ago(300) }),
    )
    for (let i = 0; i < 30; i++) {
      jobs.push(job(400 + i, i % 9 === 4 ? 'Cancelled' : 'Completed', {
        finished_at: ago(40 + i * 170), uuid: uuid(i + 1), ...(i % 7 === 3 ? { phase: 'skipped' } : {}),
      }))
    }
  }
  if (kind === 'error') {
    jobs.push(
      job(303, 'Failed', { input_path: `D:\\media\\incoming\\${HOSTILE}.mov`, error_category: 'io_disk_full', error: `No space left: ${HOSTILE}`, finished_at: ago(3) }),
      job(304, 'Failed', { error_category: 'a_code_from_the_future', error: 'Something new happened', finished_at: ago(2) }),
      job(305, 'Failed', { error_category: 'db_mark_ready_failed', error: 'database is locked', finished_at: ago(1) }),
    )
  }
  if (kind === 'error') {
    jobs.push(
      job(306, 'Failed', { error_category: 'validation_failure', error: 'Quality check failed', finished_at: ago(4), uuid: uuid(503) }),
      job(307, 'Completed', { finished_at: ago(5), uuid: uuid(504) }),
    )
  }
  const assets: Json[] = []
  for (let n = 1; n <= (kind === 'big' ? 5000 : some ? 60 : 0); n++) assets.push(asset(n))
  if (some) {
    assets.push(asset(500, { display_name: 'Απόσπασμα από το 1', current_path: assets[0]!.current_path, parent_uuid: assets[0]!.uuid, duration_ms: assets[0]!.duration_ms, trim_in_ms: 4000, trim_out_ms: 9000 }))
    assets.push(asset(501, { display_name: HOSTILE, virtual_folder: `/${HOSTILE}` }))
    if (kind === 'error') {
      const found = (severity: string, code: string, measured: string) => ({ passed: severity !== 'error', findings: [{ severity, code, message: code, measured }] })
      assets.push(asset(503, { status: 'error', warnings: ['output_loudness_off_target'], qc_report: found('error', 'output_loudness_off_target', '-31.0 LUFS') }))
      assets.push(asset(504, { display_name: 'Παλιό ντοκιμαντέρ', warnings: ['silent_audio_loudness_skipped'], qc_report: found('warning', 'silent_audio_loudness_skipped', '-91.0 LUFS') }))
    }
    assets.push(asset(502, { status: 'processing', duration_ms: 0, display_name: 'source_1' }))
  }
  return {
    kind,
    jobs,
    assets,
    bin: some ? [asset(601, { deleted_at: ago(900), original_virtual_folder: '/Spots', virtual_folder: '/Recycle Bin' })] : [] as Json[],
    paused: false,
    order: [] as unknown[],
    uploads: new Map<string, { offset: number; size: number }>(),
    pausedSince: null as string | null,
    state: kind === 'error' ? 'stopped' : 'running',
    restart: false,
    asked: false,
    onAir: null as boolean | null,
    log: Array.from({ length: 80 }, (_, i) => ({
      seq: i + 1,
      text: `2026-01-01 10:00:${String(i % 60).padStart(2, '0')} [${i % 17 === 5 ? 'WARN' : i % 23 === 9 ? 'ERROR' : 'INFO'}] line ${i + 1} ${i === 9 ? HOSTILE : ''}`,
    })),
    notifications: {
      events: { job_failed: true, low_space: true, stopped: true, job_done: false },
      low_space_gb: 500,
      language: 'el',
      event_log: false,
      email: { enabled: false, host: '', port: 587, security: 'starttls', user: '', from: '', to: [], password_set: false },
      webhook: { enabled: false, url_set: false, secret_set: false },
      last: [],
    } as Json,
    config: {
      paths: {
        watch_folder: 'D:\\media\\incoming',
        target_folder: 'D:\\media\\playout',
        input_folders: [
          { path: 'D:\\media\\incoming\\spots', content_type: 'spot', folder: '/Spots', priority: 'high' },
          { path: '\\\\nas\\exchange\\ταινίες', content_type: 'movie', folder: '/Ταινίες', priority: null },
        ],
      },
      encoding: { preset: 'medium', ffmpeg_threads: 0, cpu_cores: 0, audio_codec: 'aac', audio_bitrate: '320k', tune: 'film', probesize: '50M', analyzeduration: '50M' },
      audio_policy: { mode: 'ebu_r128', codec: 'aac', bitrate: '320k', sample_rate_hz: 48000, channels: 2, dual_mono: false, preserve_original: false },
      profiles: {
        a: { enabled: true, crf: 22, maxrate: '20M', bufsize: '30M' },
        b: { enabled: true, crf: 21, maxrate: '20M', bufsize: '30M' },
        c: { enabled: true, crf: 18, maxrate: '8M', bufsize: '12M' },
      },
      ingestion: { settle_secs: 5, poll_secs: 10, max_concurrency: 2, stable_polls_min: 2, retry_policy: 'fixed', auto_retry_on_start: true, max_attempts: 2, retry_delay_ms: 2000, clean_source_after_success: false, include_extensions: ['mp4', 'mov', 'mxf', 'mkv'], exclude_extensions: ['tmp', 'part'], upload_max_gb: 200 },
      logging: { level: 'info', retain_days: 14 },
      server: {
        web_port: 4353, bind_address: '127.0.0.1', allowed_origins: [], allowed_hosts: [], api_token_set: false,
        restart_needed: false, running: { web_port: 4353, bind_address: '127.0.0.1' },
      },
      performance: { profile: 'normal', analysis: 'auto', previews: 'auto' },
      system: { available_logical_cores: 12 },
      initialized: kind !== 'first',
    } as Record<string, Json | boolean>,
  }
}

export function mockService(): Plugin {
  let w = world('full')
  let ticking = 0
  const started = Date.now()
  const streams = new Set<ServerResponse>()
  const send = (event: string, data: unknown) => {
    for (const s of streams) s.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`)
  }
  const find = (id: string) => w.jobs.find((j) => j.id === id)
  const changed = (j: Json, over: Json) => send('job_update', { job: Object.assign(j, over) })

  function tick() {
    if (w.state !== 'running') return
    for (const j of w.jobs) {
      if (j.state !== 'Processing' || j.phase !== 'encoding') continue
      const percent = ((j.progress as number) + 0.4) % 100
      Object.assign(j, { progress: percent, current_time_ms: percent * 15_000, current_frame: Math.round(percent * 375) })
      send('progress', { id: j.id, percent, current_time_ms: j.current_time_ms, duration_ms: j.duration_ms, determinate: true, current_frame: j.current_frame, fps: 103, bitrate: '8421kbits/s', speed: '4.12x', stage: 'Encoding' })
    }
  }

  const status = () => ({
    running: w.state === 'running',
    state: w.state,
    generation: 1,
    restart_required: w.restart,
    start_error: w.kind === 'error' ? 'The target folder does not answer: \\\\nas\\playout' : null,
    waiting_for_folder: false,
    air_guard: { mode: w.onAir ? 'guarded' : 'normal', on_air: w.onAir, heard: w.onAir !== null, contact_lost: false, cpu_percent: 25, cpu_limit: 'applied' },
    queue: { paused: w.paused, paused_since: w.pausedSince, waiting: w.jobs.filter((j) => j.state === 'Pending').length },
    previews: { active: false, backlog: 1840, waiting_for: w.asked ? null : 'start', asked: w.asked },
  })

  /** `error`: a disk that is almost full; `empty`: no history yet, as on the first day. */
  const overview = () => {
    const TB = 1e12
    const bad = w.kind === 'error'
    const none = !some(w.kind)
    const speeds = [2.8, 3.1, 3.3, 3.2, null, null, null, 1.9, 2.4, 3, 3.4, 3.5, 3.2, 3.1, 2.7, 2.2, 2.9, 3.3, 3.4, 3.1, 3, 3.2, 3.4, 3.2]
    return {
      at: new Date().toISOString(),
      target: { free_bytes: bad ? 0.2 * TB : 1.4 * TB, total_bytes: 8 * TB },
      watch: { free_bytes: 0.4 * TB, total_bytes: 2 * TB, same_volume: false },
      fill: none ? { bytes: 0, days: 0, per_day: null, days_left: null } : { bytes: 0.3 * TB, days: 5, per_day: 0.06 * TB, days_left: bad ? 3 : 23 },
      bin: none ? { assets: 0, bytes: 0 } : { assets: 12, bytes: 0.31 * TB },
      hours: speeds.map((s, i) => {
        const work = s === null || none ? 0 : 3_600_000
        return { start: new Date(Math.floor(Date.now() / 3.6e6) * 3.6e6 - (23 - i) * 3.6e6).toISOString(), media_ms: work * (s ?? 0), work_ms: work, speed: work ? s : null }
      }),
    }
  }

  const RANK: Record<string, number> = { now: 0, high: 1, normal: 2, low: 3 }
  const waitingOrder = () => {
    const rank = (j: Json) => RANK[String(j.priority ?? 'normal')]!
    const place = (j: Json) => (w.order.indexOf(j.id) + 1 || Infinity)
    const waiting = w.jobs.filter((j) => j.state === 'Pending')
    return waiting.sort((x, y) => rank(x) - rank(y) || (place(x) === place(y) ? 0 : place(x) - place(y))).map((j) => j.id)
  }
  const summary = (a: Json): Json => ({
    fingerprint: 1, tp: 'None', mezzanine_ok: a.status === 'ready', fps: 25, fps_num: 25, fps_den: 1,
    total_frames: Math.round((a.duration_ms as number) / 40), gop_frames: 25, keyframe_safe_start_ms: 0, keyframe_count: 300,
    is_subclip: a.trim_in_ms !== 0, sidecar_exists: a.uuid !== uuid(3), display_path: a.current_path, ...a,
  })
  const jobSummary = (j: Json): Json => ({
    input_path_display: String(j.input_path).split('\\').pop(), attempt: 1, max_attempts: 2,
    stderr_lines_count: (j.stderr_log as string[] | undefined)?.length ?? 0, ...j,
  })

  function answer(method: string, path: string, q: URLSearchParams, body: Json): [number, unknown, Json?] {
    const ok = { success: true }
    const [, a, b, c] = path.split('/')
    if (path === '/health') return [200, { status: 'ok', service: 'PlayoutTranscode', version: '4.0.0-dev', toolchain_ready: true, service_running: w.state === 'running', uptime_ms: Date.now() - started + 9e6 }]
    if (path === '/stats') return [200, {}]
    if (path === '/overview') return [200, overview()]
    if (path === '/service/status') return [200, status()]
    if (path === '/service/start') return (w.state = 'running'), (w.restart = false), [200, ok]
    if (path === '/service/stop') return (w.state = 'stopped'), [200, ok]
    if (path === '/previews/start' || path === '/previews/stop') return (w.asked = b === 'start'), [200, ok]
    if (path === '/host-hint/release') return (w.onAir = false), [200, ok]
    if (path === '/toolchain') {
      const found = w.kind !== 'error'
      return [200, { ffmpeg_found: found, ffprobe_found: found, ffmpeg_version: found ? '7.1' : null, ffprobe_version: found ? '7.1' : null, bin_dir: '' }]
    }
    if (path === '/watchfolder') {
      const paths = w.config.paths as Json
      return [200, { ...paths, ...(w.config.ingestion as Json), missing_folders: some(w.kind) ? ['\\\\nas\\exchange\\ταινίες'] : [] }]
    }
    if (path === '/download/status') return [200, { status: 'idle' }]
    if (path === '/download/start') return [200, { success: false }]
    if (path === '/logs') {
      const since = Number(q.get('since') ?? 0)
      if (since) w.log.push({ seq: w.log[w.log.length - 1]!.seq + 1, text: `${new Date().toISOString()} [INFO] tick` })
      return [200, { lines: w.log.filter((l) => l.seq > since), next: w.log[w.log.length - 1]!.seq, dropped: false }]
    }
    if (path === '/notifications' && method === 'GET') return [200, w.notifications]
    if (path === '/notifications') {
      const n = w.notifications as Record<string, Json>
      const mail = body.email as Json
      const errors = mail.enabled && !mail.host ? [{ key: 'email.host', code: 'required' }] : []
      if (errors.length) return [422, { error: 'invalid', errors }]
      const { password, ...m } = mail
      const { secret, url, ...h } = body.webhook as Json
      n.email = { ...n.email, ...m, ...(password !== undefined && { password_set: !!password }) }
      n.webhook = { ...n.webhook, ...h, ...(url ? { url_set: true, host: new URL(String(url)).host } : {}), ...(secret !== undefined && { secret_set: !!secret }) }
      Object.assign(n, { events: body.events, low_space_gb: body.low_space_gb, language: body.language, event_log: body.event_log })
      return [200, n]
    }
    if (path === '/notifications/test') {
      const ok = body.channel === 'webhook'
      const line = { channel: body.channel, at: new Date().toISOString(), ok, ...(!ok && { error: 'login' }) }
      const n = w.notifications as { last: Json[] }
      n.last = [line, ...n.last.filter((x) => x.channel !== body.channel)]
      return [200, ok ? { ok } : { ok, error: 'login' }]
    }
    if (path === '/config' && method === 'GET') return [200, w.config]
    if (path === '/config') {
      if (!String((body.paths as Json).watch_folder).trim()) return [422, { error: 'paths.watch_folder must not be empty' }]
      const had = w.config.server as Json
      const asked = (body.server ?? {}) as Json
      const errors: Json[] = []
      if (asked.web_port === 80) errors.push({ key: 'server.web_port', code: 'port_taken' })
      const [bind, token] = [asked.bind_address ?? had.bind_address, asked.api_token ?? (had.api_token_set ? 'x' : '')]
      if (bind !== '127.0.0.1' && !token) errors.push({ key: 'server.api_token', code: 'token_needed' })
      if (errors.length) return [422, { error: 'Config validation', errors }]
      const lockout = Object.keys(asked).filter((k) => k !== 'allowed_origins')
      if (lockout.length && !body.confirm_lockout) return [409, { error: 'confirm_needed', lockout }]
      if (body.server) {
        if ('api_token' in asked) asked.api_token_set = !!asked.api_token
        delete asked.api_token
        asked.restart_needed = true
      }
      delete (body as Json).confirm_lockout
      const { profile_a, profile_b, profile_c, ...rest } = body as Record<string, Json>
      for (const [k, v] of Object.entries(rest)) w.config[k] = { ...(w.config[k] as Json), ...v }
      const p = w.config.profiles as Record<string, Json>
      Object.assign(p.a!, profile_a)
      Object.assign(p.b!, profile_b)
      Object.assign(p.c!, profile_c)
      w.config.initialized = true
      w.restart = w.state === 'running'
      return [200, ok]
    }
    if (a === 'queue' && b) {
      w.paused = b === 'pause'
      w.pausedSince = w.paused ? new Date().toISOString() : null
      send('queue', {})
      return [200, ok]
    }
    if (a === 'queue') {
      return [200, { order: waitingOrder() }]
    }
    if (a === 'jobs' && !b) return [200, w.jobs]
    if (path === '/jobs/retry-failed') {
      const failed = w.jobs.filter((j) => j.state === 'Failed')
      failed.forEach((j) => changed(j, { state: 'Pending', phase: 'queued', current_stage: 'Re-queued' }))
      return [200, { submitted: failed.length, source_missing: 0, errors: 0 }]
    }
    if (path === '/jobs/finished') {
      const ids = w.jobs.filter((j) => j.state === 'Failed').map((j) => j.id)
      w.jobs = w.jobs.filter((j) => j.state !== 'Failed')
      send('job_removed', { ids })
      return [200, { dismissed: ids.length, ids }]
    }
    if (a === 'jobs') {
      const j = find(b!)
      if (!j) return [404, { error: 'no such job' }]
      if (c === 'place') {
        const order = waitingOrder()
        const other = find(String(body.before ?? body.after))
        if (j.state !== 'Pending' || other?.state !== 'Pending') return [409, { error: 'not_waiting', order }]
        order.splice(order.indexOf(j.id), 1)
        order.splice(order.indexOf(other.id) + (body.after ? 1 : 0), 0, j.id)
        w.order = order
        changed(j, { priority: other.priority === 'now' ? 'high' : other.priority })
        send('queue', {})
        return [200, { success: true, order: waitingOrder() }]
      }
      if (c === 'priority') changed(j, { priority: body.priority === 'normal' ? undefined : body.priority })
      else if (c === 'retry') changed(j, { state: 'Pending', phase: 'queued', current_stage: 'Re-queued', error: undefined, error_category: undefined })
      else if (c === 'cancel') changed(j, { state: 'Cancelled', phase: 'cancelled', finished_at: new Date().toISOString() })
      else {
        w.jobs = w.jobs.filter((x) => x !== j)
        send('job_removed', { ids: [b] })
      }
      return [200, ok]
    }
    if (a === 'assets' && !b) {
      const from = Number(q.get('offset') ?? 0)
      return [200, w.assets.slice(from, from + Number(q.get('limit') ?? 1000)), { 'X-Total-Count': String(w.assets.length) }]
    }
    if (path === '/recycle-bin') return [200, w.bin, { 'X-Total-Count': String(w.bin.length) }]
    if (path === '/in-use/check') {
      const uuids = body.uuids as unknown as string[]
      const used = uuids.filter((u) => u === uuid(1) || u === uuid(2)).map((u, i) => ({ uuid: u, by_uuid: u, display_name: String(w.assets.find((x) => x.uuid === u)?.display_name), client: 'aether', at: ago(i ? 90 : 1), fresh: !i }))
      return [200, { known: w.kind !== 'big', truncated: false, used }]
    }
    if (path === '/ingest') {
      if (!/\.(mp4|mov|mxf|mkv)$/i.test(String(body.filename))) return [415, { error: 'extension_not_accepted' }]
      const id = uuid(70_000 + w.uploads.size)
      w.uploads.set(id, { offset: 0, size: Number(body.size_bytes) })
      return [201, { upload_id: id, offset: 0, size_bytes: body.size_bytes, state: 'receiving' }]
    }
    if (a === 'ingest') {
      const u = w.uploads.get(b!)
      if (!u) return [404, { error: 'upload_not_found' }]
      if (method === 'DELETE') w.uploads.delete(b!)
      return [200, { offset: u.offset, size_bytes: u.size, state: u.offset >= u.size ? 'accepted' : 'receiving' }]
    }
    if (a === 'assets') {
      const found = w.assets.find((x) => x.uuid === b) ?? w.bin.find((x) => x.uuid === b)
      if (!found) return [404, { error: 'no such asset' }]
      if (c === 'trash') {
        w.bin.push({ ...found, deleted_at: new Date().toISOString(), original_virtual_folder: found.virtual_folder })
        w.assets = w.assets.filter((x) => x !== found)
      } else if (c === 'purge') {
        w.assets = w.assets.filter((x) => x !== found)
        w.bin = w.bin.filter((x) => x !== found)
        const kept = w.assets.some((x) => x.current_path === found.current_path)
        return [200, { media_removed: q.get('delete_file') === 'true' && !kept, warnings: kept ? ['file is still used'] : [] }]
      } else if (c === 'restore') {
        w.bin = w.bin.filter((x) => x !== found)
        w.assets.push({ ...found, deleted_at: undefined, virtual_folder: found.original_virtual_folder })
        send('assets_changed', { uuid: b })
      } else if (c === 'clear-verdict') found.retry_suppressed = false
      else if (c === 'rename') found.display_name = body.display_name
      else if (c === 'trim') Object.assign(found, body)
      else if (c === 'subclip') {
        const made = { ...found, ...body, uuid: uuid(80_000 + w.assets.length), parent_uuid: b }
        w.assets.push(made)
        return [201, made]
      } else if (c === 'play') return [409, { error: 'file_missing' }]
      else if (!c && w.bin.includes(found)) return [404, { error: 'in the bin' }]
      return [200, c ? ok : found]
    }
    if (a === 'db') {
      if (b === 'overview') {
        const n = (list: Json[], key: string, value: string) => list.filter((x) => x[key] === value).length
        return [200, { total_assets: w.assets.length, master_clips: Math.max(0, w.assets.length - 1), subclips: Math.min(1, w.assets.length), trashed_assets: w.bin.length, ready_assets: n(w.assets, 'status', 'ready'), total_jobs: w.jobs.length, completed_jobs: n(w.jobs, 'state', 'Completed'), failed_jobs: n(w.jobs, 'state', 'Failed'), db_size_bytes: 7_340_032, wal_mode: true }]
      }
      if (b === 'folders') return [200, ['/', '/Spots', '/Ταινίες'].map((f, i) => ({ virtual_folder: f, color: i ? '#3b82f6' : null, asset_count: 20, ready_count: 18, trashed_count: i }))]
      if (b === 'schema') return [200, [{ table_name: 'media_assets', row_count: w.assets.length, columns: [{ cid: 0, name: 'uuid', col_type: 'TEXT', not_null: true, is_pk: true }, { cid: 1, name: 'status', col_type: 'TEXT', not_null: false, is_pk: false }] }]]
      const list = b === 'assets' ? (q.get('filter') === 'trashed' ? w.bin : w.assets) : w.jobs
      const one = b === 'assets' ? summary : jobSummary
      if (c) {
        const x = list.find((r) => r.uuid === c || r.id === c) ?? w.bin.find((r) => r.uuid === c)
        if (!x) return [404, { error: 'not found' }]
        return [200, { summary: one(x), keyframe_sample: [0, 1000, 2000], stderr_log_tail: x.stderr_log ?? [], warnings_json: '[]', keyframe_offsets_json: '[]', cancel_requested: false }]
      }
      const want = (q.get('search') ?? '').toLowerCase()
      const filter = q.get('state') ?? q.get('filter') ?? 'all'
      const hits = list.filter((r) =>
        (!want || JSON.stringify(r).toLowerCase().includes(want)) &&
        (['all', 'trashed'].includes(filter) || r.state === filter || r.status === filter || (filter === 'subclip') === (r.trim_in_ms !== 0) && ['master', 'subclip'].includes(filter)))
      const limit = Number(q.get('limit') ?? 25)
      const offset = Number(q.get('offset') ?? 0)
      return [200, { items: hits.slice(offset, offset + limit).map(one), total: hits.length, limit, offset }]
    }
    return [404, { error: `The mock has no ${method} ${path}` }]
  }

  async function handle(req: IncomingMessage, res: ServerResponse) {
    const url = new URL(req.url ?? '/', 'http://mock')
    const path = url.pathname.replace(/^\/api(\/v2)?/, '')
    const reply = (code: number, data: unknown, headers: Json = {}) => {
      res.writeHead(code, { 'Content-Type': 'application/json', ...(headers as Record<string, string>) })
      res.end(JSON.stringify(data))
    }
    if (w.kind === 'token' && req.headers['x-api-token'] !== 'dev' && url.searchParams.get('token') !== 'dev') {
      return reply(401, { error: 'unauthorized' })
    }
    if (path === '/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' })
      res.write('event: connected\ndata: {}\n\n')
      streams.add(res)
      req.on('close', () => streams.delete(res))
      return
    }
    const picture = /^\/assets\/([^/]+)\/thumb$/.exec(path)
    if (picture) {
      // Drawn, so that no picture of anybody's material is in the repository.
      const hue = (parseInt(picture[1]!.slice(0, 8), 16) * 47) % 360
      res.writeHead(200, { 'Content-Type': 'image/svg+xml' })
      return res.end(
        `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 90"><defs><linearGradient id="s" x2="0" y2="1"><stop stop-color="hsl(${hue} 60% 25%)"/><stop offset="1" stop-color="hsl(${hue + 40} 70% 60%)"/></linearGradient></defs><path fill="url(#s)" d="M0 0h160v90H0z"/><circle cx="${30 + (hue % 100)}" cy="34" r="10" fill="#fff8" /><path fill="hsl(${hue} 40% 15%)" d="M0 70 40 44 72 66 104 38 160 72V90H0z"/></svg>`,
      )
    }
    const film = /^\/(assets\/[^/]+\/filmstrip|jobs\/[^/]+\/film)$/.exec(path)
    if (film) {
      const tiles = Array.from({ length: 40 }, (_, i) => `<path fill="hsl(${i * 9} 45% ${20 + (i % 5) * 8}%)" d="M${i * 16} 0h16v9h-16z"/>`)
      res.writeHead(200, { 'Content-Type': 'image/svg+xml' })
      return res.end(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 9" preserveAspectRatio="none">${tiles.join('')}</svg>`)
    }
    if (/^\/assets\/[^/]+\/waveform$/.test(path)) {
      const loudness = Array.from({ length: 700 }, (_, i) => (i > 300 && i < 320 ? null : -23 + Math.sin(i * 1.7) * 2.2 + Math.sin(i * 0.37) * 2.6))
      return reply(200, { version: 1, loudness_step_ms: 3000, loudness, peaks: [] })
    }
    const piece = /^\/ingest\/([^/]+)$/.exec(path)
    if (piece && req.method === 'PUT') {
      const u = w.uploads.get(piece[1]!)
      if (!u) return reply(404, { error: 'upload_not_found' })
      for await (const chunk of req) u.offset += (chunk as Buffer).length
      return reply(200, { offset: u.offset, size_bytes: u.size, state: u.offset >= u.size ? 'accepted' : 'receiving' })
    }
    let text = ''
    for await (const chunk of req) text += chunk
    const [code, data, headers] = answer(req.method ?? 'GET', path, url.searchParams, text ? (JSON.parse(text) as Json) : {})
    reply(code, data, headers)
  }

  return {
    name: 'mock-service',
    apply: (_config, env) => env.command === 'serve' && !process.env.VITEST && !process.env.TRANSCODER_URL,
    configureServer(server) {
      ticking = Number(setInterval(tick, 250))
      server.httpServer?.on('close', () => clearInterval(ticking))
      server.middlewares.use((req, res, next) => {
        const url = new URL(req.url ?? '/', 'http://mock')
        const pick = url.searchParams.get('mock') as Scenario | null
        if (pick && SCENARIOS.includes(pick)) {
          w = world(pick)
          for (const s of streams) s.end()
        }
        if (!url.pathname.startsWith('/api/')) return next()
        handle(req, res).catch((e) => {
          res.statusCode = 500
          res.end(String(e))
        })
      })
    },
  }
}

function some(kind: Scenario) {
  return kind !== 'empty' && kind !== 'first'
}
