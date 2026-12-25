/**
 * Files on their way from this page to the input folder, one after the other.
 *
 * They go in pieces, so a lost connection or a restarted service costs one
 * piece. What was begun is remembered after the page closes, but a browser does
 * not give the file back: the operator picks it once more, and it goes on from
 * where it was.
 */
import { computed, shallowRef, ref } from 'vue'
import { apiFetch, isAuthRequired } from '../api/auth'
import { call } from '../api/call'
import { isKey, t } from '../i18n'

export type UploadState =
  | 'waiting' // for its turn
  | 'sending'
  | 'checking' // the service looks at the whole file
  | 'retrying' // no answer; it goes on by itself
  | 'paused'
  | 'lost' // begun before the page closed: the file has to be picked again
  | 'done'
  | 'known' // the same file is in the library already
  | 'failed'

export interface Upload {
  key: number
  name: string
  size: number
  modified: number
  sent: number
  state: UploadState
  /** Bytes a second, lately. */
  speed: number
  id?: string
  /** The code of the service. The page says it in its language. */
  why?: string
  asset?: string
}
interface Kept {
  id: string
  name: string
  size: number
  modified: number
}

const STORAGE_KEY = 'playout-transcode.uploads'
const MB = 1024 * 1024
const PIECE = { least: 1 * MB, first: 4 * MB, most: 64 * MB }
/** Between two tries, in seconds. The last one goes on for ever. */
const AGAIN = [1, 2, 5, 10, 30]
/** Said by the service about a state that passes by itself. */
const PASSING = new Set([
  'upload_busy', 'offset_mismatch', 'too_many_uploads', 'nothing_sent', 'connection_lost',
  'check_unavailable', 'watch_folder_unavailable', 'database_error', 'unauthorized', 'too_many_failed_attempts',
])

export const uploads = shallowRef<Upload[]>([])
const files = new Map<number, File>()
const stops = new Map<number, AbortController>()
let lastKey = 0
let busy = false

/** The panel is on screen. */
export const uploadsOpen = ref(false)
/** Leaving the page would stop these. */
export const uploading = computed(() =>
  uploads.value.some((u) => ['waiting', 'sending', 'checking', 'retrying'].includes(u.state)),
)

const get = (key: number) => uploads.value.find((u) => u.key === key)
function change(key: number, over: Partial<Upload>) {
  uploads.value = uploads.value.map((u) => (u.key === key ? { ...u, ...over } : u))
  if ('id' in over || 'state' in over) keep()
}

/** Ids this page has had. The others in the memory are of another tab. */
const ours = new Set<string>()
function remembered(): Kept[] {
  try {
    const all = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '[]') as Kept[]
    return Array.isArray(all) ? all.filter((k) => k && typeof k.id === 'string' && typeof k.name === 'string') : []
  } catch {
    return [] // somebody else's data
  }
}

/** Tabs of one browser tell each other what they are sending. */
const tabs = typeof BroadcastChannel === 'undefined' ? null : new BroadcastChannel(STORAGE_KEY)
const elsewhere = new Set<string>()
if (tabs) {
  // Nothing waits for it to close, when the tests run outside a browser.
  ;(tabs as unknown as { unref?: () => void }).unref?.()
  tabs.onmessage = (e: MessageEvent) => {
    const said = e.data as { ask?: boolean; sending?: string[] } | null
    if (Array.isArray(said?.sending)) said.sending.forEach((id) => elsewhere.add(id))
    else if (said?.ask) tabs.postMessage({ sending: uploads.value.filter((u) => u.id && files.has(u.key)).map((u) => u.id!) })
  }
}

function keep() {
  for (const u of uploads.value) if (u.id) ours.add(u.id)
  const mine: Kept[] = uploads.value
    .filter((u) => u.id && !['done', 'known', 'failed'].includes(u.state))
    .map((u) => ({ id: u.id!, name: u.name, size: u.size, modified: u.modified }))
  const open = [...remembered().filter((k) => !ours.has(k.id)), ...mine]
  try {
    if (open.length) localStorage.setItem(STORAGE_KEY, JSON.stringify(open))
    else localStorage.removeItem(STORAGE_KEY)
  } catch {
    /* no storage: they end with the page */
  }
}

/** Ends early when somebody stops the upload it belongs to. */
const pause = (seconds: number, stop?: AbortSignal) =>
  new Promise<void>((done) => {
    const timer = setTimeout(done, seconds * 1000)
    stop?.addEventListener('abort', () => (clearTimeout(timer), done()), { once: true })
    if (stop?.aborted) done()
  })
const path = (id: string) => `/api/v2/ingest/${encodeURIComponent(id)}`

export function reason(code: string): string {
  const key = `upload.${code}`
  return isKey(key) ? t(key) : code
}

/** What an earlier page left behind. Asks the service how far each got. */
export async function recallUploads() {
  if (uploads.value.length) return
  const kept = remembered()
  if (!kept.length) return
  elsewhere.clear()
  tabs?.postMessage({ ask: true })
  if (tabs) await pause(0.3)
  for (const k of kept) {
    // Another tab is sending it at this moment.
    if (elsewhere.has(k.id)) continue
    const r = await call<{ offset: number; state: string }>(path(k.id))
    // Gone after a day, or finished without this page.
    if (r.status === 404 || r.data.state === 'accepted') {
      ours.add(k.id)
      continue
    }
    if (uploads.value.some((u) => u.id === k.id)) continue
    uploads.value = [
      ...uploads.value,
      { ...k, size: Number(k.size) || 0, key: ++lastKey, sent: r.data.offset ?? 0, state: 'lost', speed: 0 },
    ]
  }
  keep()
}

export function addUploads(list: Iterable<File>, as: { type?: string; folder?: string }) {
  for (const file of list) {
    const begun = uploads.value.find(
      (u) => u.state === 'lost' && u.name === file.name && u.size === file.size && u.modified === file.lastModified,
    )
    if (begun) {
      files.set(begun.key, file)
      change(begun.key, { state: 'waiting' })
      continue
    }
    const key = ++lastKey
    files.set(key, file)
    wishes.set(key, as)
    uploads.value = [
      ...uploads.value,
      { key, name: file.name, size: file.size, modified: file.lastModified, sent: 0, state: 'waiting', speed: 0 },
    ]
  }
  void work()
}
const wishes = new Map<number, { type?: string; folder?: string }>()

export function pauseUpload(key: number) {
  change(key, { state: 'paused', speed: 0 })
  stops.get(key)?.abort()
}
export function resumeUpload(key: number) {
  change(key, { state: 'waiting', why: undefined })
  void work()
}

/** Off the list. What has arrived is thrown away, unless it is whole. */
export async function dropUpload(key: number) {
  const u = get(key)
  if (!u) return
  uploads.value = uploads.value.filter((x) => x.key !== key)
  files.delete(key)
  wishes.delete(key)
  stops.get(key)?.abort()
  keep()
  if (!u.id || ['done', 'known'].includes(u.state)) return
  // Busy while the piece that was just cut off is being closed.
  for (const wait of AGAIN) {
    const r = await call(path(u.id), { method: 'DELETE' })
    if (r.ok || (r.status !== 0 && !PASSING.has(r.error))) return
    await pause(wait)
  }
}

export function clearUploads() {
  // Of a failed one the pieces are still on the disk of the service.
  for (const u of uploads.value) if (u.state === 'failed' && u.id) void dropUpload(u.key)
  uploads.value = uploads.value.filter((u) => !['done', 'known', 'failed'].includes(u.state))
}

async function work() {
  if (busy) return
  busy = true
  try {
    for (;;) {
      const next = uploads.value.find((u) => u.state === 'waiting')
      if (!next) return
      await send(next.key)
    }
  } finally {
    busy = false
  }
}

const readable = (file: File, at: number) =>
  file.slice(at, at + 1).arrayBuffer().then(() => true, () => false)

async function send(key: number) {
  const file = files.get(key)
  if (!file) return change(key, { state: 'lost' })
  const stop = new AbortController()
  stops.set(key, stop)
  let tries = 0
  let piece = PIECE.first
  const going = () => !stop.signal.aborted && get(key) !== undefined
  const fail = (code: string) => change(key, { state: 'failed', why: code, speed: 0 })
  /** Waits, and asks how far the service really got. False: it is over. */
  async function again(): Promise<boolean> {
    if (!going()) return false
    change(key, { state: 'retrying', speed: 0 })
    do {
      await pause(AGAIN[Math.min(tries++, AGAIN.length - 1)]!, stop.signal)
    } while (going() && isAuthRequired())
    const u = get(key)
    if (!going() || !u?.id) return going()
    const r = await call<{ offset: number; state: string; asset_uuid: string }>(path(u.id), { signal: stop.signal })
    if (!going()) return false
    if (r.status === 404) return fail('upload_not_found'), false
    if (r.ok) change(key, { sent: r.data.offset ?? u.sent })
    if (r.data.state === 'accepted') return finish(key, r.data.asset_uuid), false
    return true
  }

  try {
    while (going()) {
      const u = get(key)!
      if (!u.id) {
        const as = wishes.get(key)
        const r = await call<{ upload_id: string }>('/api/v2/ingest', {
          method: 'POST',
          body: {
            filename: file.name,
            size_bytes: file.size,
            content_type: as?.type || undefined,
            folder: as?.folder || undefined,
          },
        })
        if (r.ok && r.data.upload_id) {
          // Also when it was dropped meanwhile: what was begun has to go.
          if (get(key)) change(key, { id: r.data.upload_id })
          else void call(path(r.data.upload_id), { method: 'DELETE' })
          tries = 0
        } else if (r.status === 0 || PASSING.has(r.error)) {
          if (!(await again())) return
        } else return fail(r.error)
        continue
      }

      const end = Math.min(file.size, u.sent + piece)
      change(key, { state: u.sent >= file.size || end >= file.size ? 'checking' : 'sending', why: undefined })
      const began = performance.now()
      let r: Response | null = null
      let said: { offset?: number; state?: string; error?: string } = {}
      try {
        r = await apiFetch(`${path(u.id)}?offset=${u.sent}`, {
          method: 'PUT',
          headers: { 'Content-Type': 'application/octet-stream' },
          body: file.slice(u.sent, end),
          signal: stop.signal,
        })
        said = await r.json()
      } catch {
        if (!going()) return
        if (!(await readable(file, u.sent))) return fail('file_gone')
      }
      if (!going()) return
      if (r?.ok) {
        const took = Math.max(1, performance.now() - began)
        if (said.state === 'accepted') return await finished(key, u.id)
        tries = 0
        const speed = ((end - u.sent) / took) * 1000
        change(key, { sent: said.offset ?? end, speed: u.speed ? u.speed * 0.7 + speed * 0.3 : speed })
        // About a second for each: often enough to see it move.
        if (took < 700) piece = Math.min(PIECE.most, piece * 2)
        else if (took > 2500) piece = Math.max(PIECE.least, piece / 2)
      } else if (said.error === 'already_accepted') {
        return await finished(key, u.id)
      } else if (!r || !said.error || PASSING.has(said.error)) {
        if (!(await again())) return
      } else if (said.error === 'not_enough_space') {
        // What arrived stays there. It goes on when somebody has made room.
        return change(key, { state: 'paused', why: said.error, speed: 0 })
      } else return fail(said.error)
    }
  } finally {
    if (stops.get(key) === stop) stops.delete(key)
  }
}

async function finished(key: number, id: string) {
  const r = await call<{ asset_uuid: string }>(path(id))
  finish(key, r.data.asset_uuid)
}
function finish(key: number, asset?: string) {
  files.delete(key)
  wishes.delete(key)
  change(key, { state: asset ? 'known' : 'done', sent: get(key)?.size ?? 0, speed: 0, asset })
}
