import { isKey, t } from '../i18n'
import { CONTENT_TYPES, type ContentType } from './contentTypes'
import type { AssetRecord } from '../composables/useEventStream'

export const clipName = (a: AssetRecord) => a.display_name || a.uuid.slice(0, 8)

/** `rating` is `age|TP|type|advisories`, all but the first optional. */
type Marked = { rating?: string; tp?: string }
const mark = (a: Marked, n: number) => (a.rating ?? '').split('|')[n]?.trim() ?? ''

export function ageOf(a: Marked): string {
  const age = mark(a, 0).toUpperCase()
  return age === 'NONE' ? '' : age
}

/** Product placement, where Aether has marked it. */
export function tpOf(a: Marked): string {
  const tp = (a.tp || mark(a, 1)).trim()
  return /^none$/i.test(tp) ? '' : tp
}

export function typeOf(a: AssetRecord): ContentType | undefined {
  const type = mark(a, 2).toLowerCase()
  return CONTENT_TYPES.find((c) => c === type)
}

/** One frame, in milliseconds. */
export const frameMs = (a: AssetRecord) => (a.fps_num && a.fps_den ? (1000 * a.fps_den) / a.fps_num : 40)

/** The nearest frame, in whole milliseconds, inside the file. */
export function onFrame(ms: number, a: AssetRecord): number {
  // The end of the file need not be the end of a frame.
  if (ms >= a.duration_ms) return a.duration_ms
  const frame = frameMs(a)
  return Math.min(a.duration_ms, Math.max(0, Math.round(Math.round(ms / frame) * frame)))
}

/** Where the frame begins that is on screen at `ms`, itself a rounded number. */
export function frameAt(ms: number, a: AssetRecord): number {
  const frame = frameMs(a)
  return onFrame(Math.floor((ms + 0.5) / frame + 1e-6) * frame, a)
}

/** What needs a look: the faults and the warnings of the check. */
export function worries(a: AssetRecord): number {
  const found = a.qc_report?.findings
  return found ? found.filter((f) => f.severity !== 'info').length : (a.warnings?.length ?? 0)
}

export const TONE: Record<string, string> = {
  ready: 'tone-ok',
  processing: 'tone-busy',
  error: 'tone-bad',
  missing: 'tone-warn',
}

/** A status this page does not know is shown as it came. */
export function statusOf(a: AssetRecord): string {
  const key = `status.${a.status}`
  return isKey(key) ? t(key) : a.status
}
