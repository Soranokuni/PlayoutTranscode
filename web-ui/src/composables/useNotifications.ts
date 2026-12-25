/** The form of what is told outside the page: by email and by webhook. */
import { computed, effectScope, ref, watch } from 'vue'
import { call } from '../api/call'
import { isKey, lang, t } from '../i18n'
import { toast } from '../lib/toast'

export const KINDS = ['job_failed', 'low_space', 'stopped', 'job_done'] as const
export type Kind = (typeof KINDS)[number]
export type Channel = 'email' | 'webhook'
export type Security = 'starttls' | 'tls' | 'none'

export interface NotificationSettings {
  events: Record<Kind, boolean>
  low_space_gb: number
  language: 'el' | 'en'
  /** To the event log of Windows too. */
  event_log: boolean
  /** What is written in config.toml could not be read, so all of it is off. */
  broken?: boolean
  email: { enabled: boolean; host: string; port: number; security: Security; user: string; from: string; to: string[]; password_set: boolean }
  /** The address itself is often the secret: only its host is told. */
  webhook: { enabled: boolean; host?: string; url_set: boolean; secret_set: boolean }
  last: { channel: Channel; at: string; ok: boolean; error?: string }[]
}

type Refused = { errors: { key: string; code: string }[] }

const why = (code: string) => {
  const key = `tell.error.${code}`
  return isKey(key) ? t(key) : code
}

function create() {
  const saved = ref<NotificationSettings | null>(null)
  const form = ref<NotificationSettings | null>(null)
  /** Typed as text, with commas. */
  const to = ref('')
  /** New ones. Empty leaves what the service keeps. */
  const password = ref('')
  const url = ref('')
  const secret = ref('')
  const error = ref('')
  const busy = ref<'' | 'save' | Channel>('')
  const unknown = ref(false)

  const recipients = () => to.value.split(/[\s,;]+/).filter(Boolean)
  const body = () => {
    if (!form.value) return null
    const { last: _l, broken: _b, email, webhook, ...rest } = form.value
    const { password_set: _p, ...mail } = email
    const hook = { enabled: webhook.enabled }
    return { ...rest, email: { ...mail, to: recipients() }, webhook: hook }
  }
  const clean = ref('')
  const dirty = computed(() => !!form.value && (JSON.stringify(body()) !== clean.value || !!password.value || !!url.value || !!secret.value))

  // What was wrong is being put right.
  watch([form, to, password, url, secret], () => { if (!busy.value) error.value = '' }, { deep: true, flush: 'sync' })

  /** The service forgets a password when it would go to another server. */
  const forgets = computed(() => {
    const [a, b] = [saved.value, form.value]
    if (!a || !b) return { email: false, webhook: false }
    const mail = (['host', 'port', 'security', 'user'] as const).some((k) => a.email[k] !== b.email[k])
    return {
      email: a.email.password_set && mail && !password.value,
      webhook: a.webhook.secret_set && !!url.value && !secret.value,
    }
  })

  function take(s: NotificationSettings) {
    saved.value = s
    form.value = JSON.parse(JSON.stringify(s)) as NotificationSettings
    to.value = s.email.to.join(', ')
    password.value = url.value = secret.value = error.value = ''
    clean.value = JSON.stringify(body())
  }

  async function load() {
    // What was typed waits here while another page is open.
    if (dirty.value) return
    const r = await call<NotificationSettings>('/api/v2/notifications')
    unknown.value = r.status === 404
    if (r.ok) take(r.data as NotificationSettings)
    else if (!unknown.value) error.value = r.error
  }

  function discard() {
    if (saved.value) take(saved.value)
  }

  async function put(extra: { email?: object; webhook?: object } = {}): Promise<boolean> {
    const b = body()
    if (!b) return false
    error.value = ''
    const r = await call<NotificationSettings & Refused>('/api/v2/notifications', {
      method: 'PUT',
      confirmed: true,
      // The first who saves decides the language of the messages.
      body: {
        ...b,
        language: saved.value?.email.enabled || saved.value?.webhook.enabled ? b.language : lang.value,
        email: { ...b.email, ...(password.value && { password: password.value }), ...extra.email },
        webhook: { ...b.webhook, ...(url.value && { url: url.value.trim() }), ...(secret.value && { secret: secret.value }), ...extra.webhook },
      },
    })
    if (r.ok) {
      take(r.data as NotificationSettings)
      return true
    }
    error.value = r.data.errors?.length
      ? r.data.errors.map(({ key, code }) => {
          const field = `tell.key.${key}`
          return `${isKey(field) ? t(field) : key}: ${why(code)}`
        }).join(' · ')
      : t('settings.saveFailed', { why: why(r.error) })
    return false
  }

  async function run(what: 'save' | Channel, work: () => Promise<unknown>) {
    if (busy.value) return
    busy.value = what
    try {
      await work()
    } finally {
      busy.value = ''
    }
  }

  const save = () => run('save', async () => {
    if (await put()) toast('success', t('settings.saved'))
  })
  /** Takes away what the service keeps, without a new one in its place. */
  const forget = (channel: Channel) => run('save', async () => {
    if (await put(channel === 'email' ? { email: { password: '' } } : { webhook: { secret: '' } })) toast('success', t('tell.forgotten'))
  })
  /** Address and secret, and with them the channel. */
  const forgetWebhook = () => run('save', async () => {
    if (await put({ webhook: { enabled: false, url: '', secret: '' } })) toast('success', t('tell.forgotten'))
  })
  /** Tries what is saved, so what was typed is saved first. */
  const test = (channel: Channel) => run(channel, async () => {
    if (dirty.value && !(await put())) return
    const r = await call<{ ok: boolean; error?: string; status?: number }>('/api/v2/notifications/test', { method: 'POST', body: { channel } })
    if (r.ok && r.data.ok) toast('success', t('tell.testOk'))
    else error.value = t('tell.testFailed', { why: why(r.data.error ?? r.error) + (r.data.status ? ` (${r.data.status})` : '') })
    await refreshLast()
  })

  async function refreshLast() {
    const r = await call<NotificationSettings>('/api/v2/notifications')
    if (r.ok && r.data.last && form.value) form.value.last = r.data.last
  }

  const last = (channel: Channel) => form.value?.last.find((x) => x.channel === channel)
  return { form, to, password, url, secret, error, busy, unknown, dirty, forgets, load, discard, save, forget, forgetWebhook, test, last, why }
}

let shared: ReturnType<typeof create> | null = null
/** In a scope of its own: what it watches does not end with the page that asked first. */
export const useNotifications = () => (shared ??= effectScope(true).run(create)!)
