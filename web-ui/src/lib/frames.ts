/** Single pictures out of a finished file, as the player would show them. */
import { call } from '../api/call'

export interface Frames {
  /** The picture at `ms` as a `blob:`, or null when there is none. */
  at: (ms: number) => Promise<string | null>
  /** Lets go of the file: the service counts who reads. */
  close: () => void
  /** When the file is let go of. */
  over: Promise<void>
}

const WAIT_MS = 20_000

/** Waits for `after`, and lets go of the file by itself once `only` pictures
 *  were asked for and came: there may be few who read at once. */
export function framesOf(uuid: string, { only = Infinity, after = Promise.resolve() }: { only?: number; after?: Promise<void> } = {}): Frames {
  const video = document.createElement('video')
  video.muted = true
  video.preload = 'auto'
  const made: string[] = []
  let closed = false

  const said = (event: string) =>
    new Promise<boolean>((done) => {
      const timer = setTimeout(() => end(false), WAIT_MS)
      const yes = () => end(true)
      const no = () => end(false)
      function end(ok: boolean) {
        clearTimeout(timer)
        video.removeEventListener(event, yes)
        video.removeEventListener('error', no)
        video.removeEventListener('emptied', no)
        done(ok)
      }
      video.addEventListener(event, yes)
      video.addEventListener('error', no)
      video.addEventListener('emptied', no)
    })

  const opened = (async () => {
    await after
    if (closed) return false
    const r = await call<{ url: string }>(`/api/v2/assets/${encodeURIComponent(uuid)}/play`, { method: 'POST' })
    const url = r.data.url ?? ''
    if (!r.ok || closed || !url.startsWith('/api/v2/play/')) return false
    video.src = url
    return said('loadeddata')
  })()

  async function take(ms: number): Promise<string | null> {
    if (!(await opened) || closed) return null
    const there = said('seeked')
    // A hair inside the frame: at its very edge the one before it may show.
    video.currentTime = ms / 1000 + 0.001
    if (!(await there) || closed) return null
    const canvas = document.createElement('canvas')
    canvas.width = 480
    canvas.height = Math.round((480 * video.videoHeight) / (video.videoWidth || 1)) || 270
    canvas.getContext('2d')?.drawImage(video, 0, 0, canvas.width, canvas.height)
    const picture = await new Promise<Blob | null>((done) => canvas.toBlob(done, 'image/jpeg', 0.85))
    if (!picture || closed) return null
    const url = URL.createObjectURL(picture)
    made.push(url)
    return url
  }

  let gone = () => {}
  const over = new Promise<void>((done) => (gone = done))
  function letGo() {
    if (video.hasAttribute('src')) {
      video.removeAttribute('src')
      video.load()
    }
    gone()
  }

  /** One after the other: it is one player. */
  let taken = 0
  let last: Promise<unknown> = Promise.resolve()
  return {
    over,
    at(ms) {
      const mine = last
        .then(() => take(ms))
        .catch(() => null)
        .finally(() => ++taken >= only && letGo())
      last = mine
      return mine
    },
    close() {
      closed = true
      made.forEach((url) => URL.revokeObjectURL(url))
      letGo()
    },
  }
}
