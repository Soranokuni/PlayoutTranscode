/** One question to the service, with an answer that never throws. */
import { t } from '../i18n'
import { apiFetch, apiFetchDestructive } from './auth'

export interface Answer<T> {
  ok: boolean
  /** 0 when nobody answered. */
  status: number
  data: Partial<T>
  /** The code or the words of the service. Empty when it went well. */
  error: string
}

interface Ask {
  method?: string
  body?: unknown
  /** The operator was asked first: see `apiFetchDestructive`. */
  confirmed?: boolean
  signal?: AbortSignal
}

export async function call<T extends object = object>(path: string, ask: Ask = {}): Promise<Answer<T>> {
  const init: RequestInit = { method: ask.method ?? 'GET', signal: ask.signal }
  if (ask.body !== undefined) {
    init.headers = { 'Content-Type': 'application/json' }
    init.body = JSON.stringify(ask.body)
  }
  let r: Response
  let text: string
  try {
    r = await (ask.confirmed ? apiFetchDestructive : apiFetch)(path, init)
    text = await r.text()
  } catch {
    return { ok: false, status: 0, data: {}, error: t('common.noAnswer') }
  }
  let data: Partial<T> & { error?: unknown } = {}
  try {
    // A proxy or a refused body answers in plain text.
    data = JSON.parse(text) as typeof data
  } catch {
    if (!r.ok) data.error = text.trim().slice(0, 200)
  }
  const said = typeof data.error === 'string' ? data.error : ''
  return { ok: r.ok, status: r.status, data, error: r.ok ? '' : said || `HTTP ${r.status}` }
}
