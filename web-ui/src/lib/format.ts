import { locale, t } from '../i18n'

export function fileName(path?: string | null): string {
  return path?.split('\\').pop()?.split('/').pop() || path || ''
}

export function number(value: number, digits = 0): string {
  return value.toLocaleString(locale.value, { minimumFractionDigits: digits, maximumFractionDigits: digits })
}

/** 1:02:03, or 2:03 under an hour. */
export function clock(ms: number): string {
  const all = Math.max(0, Math.floor(ms / 1000))
  const h = Math.floor(all / 3600)
  const m = Math.floor((all % 3600) / 60)
  const s = String(all % 60).padStart(2, '0')
  return h ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`
}

/** With thousandths, for the pages where a frame matters. */
export function exactClock(ms: number): string {
  return `${clock(ms)}.${String(Math.max(0, Math.round(ms)) % 1000).padStart(3, '0')}`
}

/** How much longer or shorter. Empty when it is neither. */
export function apart(ms: number): string {
  if (!ms) return ''
  const size = Math.abs(ms)
  return (ms > 0 ? '+' : '−') + (size < 1000 ? `${number(size / 1000, 2)} s` : clock(size))
}

function parsed(iso?: string | null): Date | null {
  if (!iso) return null
  const d = new Date(iso)
  return Number.isNaN(d.getTime()) ? null : d
}

/** The time today, with the day in front for any other day. */
export function when(iso?: string | null): string {
  const d = parsed(iso)
  if (!d) return ''
  const time = d.toLocaleTimeString(locale.value, { hour: '2-digit', minute: '2-digit', hour12: false })
  if (d.toDateString() === new Date().toDateString()) return time
  const day = d.toLocaleDateString(locale.value, { weekday: 'short', day: 'numeric', month: 'numeric' })
  return `${day} ${time}`
}

/** "3 hours ago", in the words of the browser. */
export function ago(iso: string): string {
  const min = Math.max(0, Math.round((Date.now() - (parsed(iso)?.getTime() ?? Date.now())) / 60_000))
  if (min < 1) return t('format.justNow')
  const say = new Intl.RelativeTimeFormat(locale.value, { numeric: 'always' })
  return min < 60 ? say.format(-min, 'minute') : min < 48 * 60 ? say.format(-Math.round(min / 60), 'hour') : say.format(-Math.round(min / 1440), 'day')
}

export function bytes(n: number): string {
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  while (n >= 1000 && i < units.length - 1) {
    n /= 1000
    i++
  }
  return `${number(n, i > 0 && n < 100 ? 1 : 0)} ${units[i]}`
}

/** `3.21x` as ffmpeg writes it, `3,2×` as a person reads it. */
export function speed(text?: string | null): string {
  const n = parseFloat(text ?? '')
  return Number.isFinite(n) && n > 0 ? `${number(n, 1)}×` : ''
}

export function uptime(ms: number): string {
  const min = Math.floor(ms / 60_000)
  const h = Math.floor(min / 60)
  const unit = (value: number, name: string) =>
    new Intl.NumberFormat(locale.value, { style: 'unit', unit: name, unitDisplay: 'short' }).format(value)
  if (h >= 48) return unit(Math.floor(h / 24), 'day')
  return h ? `${unit(h, 'hour')} ${unit(min % 60, 'minute')}` : unit(min, 'minute')
}

const STAGES: [RegExp, Parameters<typeof t>[0]][] = [
  [/^Queued$/, 'stage.queued'],
  [/^Checking the picture$/, 'stage.checkPicture'],
  [/^Encoding the picture$/, 'stage.encodeAfterAll'],
  [/^Waiting for a free slot$/, 'stage.waitSlot'],
  [/^Waiting: the same file/, 'stage.waitSame'],
  [/^Re-queued \(service stopped\)/, 'stage.requeuedStop'],
  [/^Re-queued \(stale crash/, 'stage.requeuedCrash'],
  [/^Re-queued/, 'stage.requeued'],
]

/** The stage as the service words it, in the language of the page where we know it. */
export function stage(text?: string | null): string {
  if (!text) return ''
  const retry = /^Retrying in (\d+)ms/.exec(text)
  if (retry) return t('queue.retryingSoon', { n: Math.ceil(Number(retry[1]) / 1000) })
  const known = STAGES.find(([pattern]) => pattern.test(text))
  return known ? t(known[1]) : text
}

/** For a search that does not ask for accents or capitals. */
export function plain(s?: string | null): string {
  return (s ?? '').normalize('NFD').replace(/\p{M}/gu, '').toLowerCase().replace(/ς/g, 'σ')
}

/** The version in the first line of a tool. Its last word is "developers". */
export function toolVersion(line?: string | null): string {
  return /version (\S+)/.exec(line ?? '')?.[1] ?? line ?? ''
}
