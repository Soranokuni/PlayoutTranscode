/**
 * Pictures of the service. An `<img>` cannot send the token, so they are
 * fetched and shown as a `blob:`, which is let go when nothing shows it.
 */
import { onScopeDispose, ref, watch, type Ref } from 'vue'
import { apiFetch } from '../api/auth'

interface Held {
  url: Promise<string | null>
  users: number
}
const held = new Map<string, Held>()

function turns(atOnce: number) {
  let busy = 0
  const waiting: (() => void)[] = []
  return async <T>(work: () => Promise<T>): Promise<T> => {
    if (busy >= atOnce) await new Promise<void>((go) => waiting.push(go))
    busy++
    try {
      return await work()
    } finally {
      busy--
      waiting.shift()?.()
    }
  }
}
/** A long library asks for many at once, and a page has six connections. */
const pictures = turns(4)
/** The service makes one at a time, up to 20 s each: nothing else waits for them. */
const films = turns(1)

/** Only an address on this service: the token goes with it. */
const ours = (path: string) => path.startsWith('/api/')

async function load(path: string, wanted: () => boolean): Promise<string | null> {
  try {
    return await (path.endsWith('/film') ? films : pictures)(async () => {
      if (!wanted()) return null
      const r = await apiFetch(path)
      if (!r.ok) return null
      const picture = await r.blob()
      return wanted() ? URL.createObjectURL(picture) : null
    })
  } catch {
    return null
  }
}

function take(path: string): Promise<string | null> {
  const h = held.get(path)
  if (h) {
    h.users++
    return h.url
  }
  const own: Held = { users: 1, url: Promise.resolve(null) }
  own.url = load(path, () => own.users > 0)
  held.set(path, own)
  return own.url
}

function letGo(path: string) {
  const h = held.get(path)
  if (!h || --h.users > 0) return
  held.delete(path)
  void h.url.then((url) => url && URL.revokeObjectURL(url))
}

/** The `blob:` of `path` while `on` is true. Null until it is there, and when
 *  there is none. */
export function useMedia(path: () => string | null | undefined, on: Ref<boolean>) {
  const url = ref<string | null>(null)
  let mine: string | null = null
  const drop = () => {
    if (mine) letGo(mine)
    mine = null
  }
  watch(
    () => (on.value ? path() : null),
    async (next) => {
      if (next === mine) return
      drop()
      url.value = null
      if (!next || !ours(next)) return
      mine = next
      const found = await take(next)
      if (mine === next) url.value = found
    },
    { immediate: true },
  )
  onScopeDispose(drop)
  return url
}
