import { expect, it, vi } from 'vitest'
import { FakeEvents, button, calls, config, mountApp, open, routes, settle } from './helpers'

const server = (over = {}) => ({
  web_port: 4353, bind_address: '127.0.0.1', allowed_hosts: [], allowed_origins: [], api_token_set: false, restart_needed: false,
  running: { web_port: 4353, bind_address: '127.0.0.1' }, ...over,
})
const sent = () => calls.filter((c) => c.method === 'PUT').map((c) => JSON.parse(c.body))
const field = (label: string) => {
  const l = [...document.querySelectorAll('label')].find((x) => x.textContent?.trim().startsWith(label))!
  return (l.htmlFor ? document.getElementById(l.htmlFor) : l.querySelector('input')) as HTMLInputElement
}
const type = async (label: string, value: string) => {
  const el = field(label)
  el.value = value
  el.dispatchEvent(new Event('input'))
  await settle()
}
const save = async () => {
  button('Αποθήκευση').click()
  await settle()
}

it('asks before a change that could lock somebody out, and sends nothing else than that change', async () => {
  let asked = 0
  await mountApp({
    'GET /api/config': config({ server: server() }),
    'PUT /api/config': (init: RequestInit) => {
      if (!JSON.parse(String(init.body)).confirm_lockout && ++asked) {
        return { status: 409, body: { error: 'confirm_needed', lockout: ['web_port'] } }
      }
      return { body: { success: true } }
    },
  })
  await open('/settings/service')
  await type('Θύρα', '4400')
  await save()
  expect(document.querySelector('.dialog')?.textContent).toContain(':4400')
  button('Άκυρο').click()
  await settle()
  expect(sent().length).toBe(1)
  expect(field('Θύρα').value).toBe('4400')
  await save()
  button('Άλλαξέ το').click()
  await settle()
  expect(asked).toBe(2)
  expect(sent().at(-1)).toMatchObject({ server: { web_port: 4400 }, confirm_lockout: true })
  expect(Object.keys(sent().at(-1).server)).toEqual(['web_port'])
  expect(document.querySelector('.dialog')).toBeNull()
})

it('shows a new key until it is saved, and never again', async () => {
  await mountApp({ 'GET /api/config': config({ server: server() }), 'PUT /api/config': { success: true } })
  await open('/settings/service')
  button('Φτιάξε νέο κλειδί').click()
  await settle()
  const key = field('Κλειδί').value
  expect(key).toMatch(/^[A-Za-z0-9_-]{43}$/)
  routes['GET /api/config'] = config({ server: server({ api_token_set: true, restart_needed: true }) })
  await save()
  expect(sent()[0].server).toEqual({ api_token: key })
  expect(document.body.innerHTML).not.toContain(key)
  expect([...document.querySelectorAll('input')].some((i) => i.value === key)).toBe(false)
  expect(JSON.stringify({ ...localStorage, ...sessionStorage })).not.toContain(key)
  expect(document.querySelector('.notices')?.textContent).toContain('περιμένουν επανεκκίνηση')
  // The next save says nothing about it.
  await open('/settings/folders')
  await type('Προσπάθειες ανά αρχείο', '4')
  await save()
  expect(sent()[1].server).toBeUndefined()
})

it('says each thing that is wrong in its own words, and keeps what was typed', async () => {
  await mountApp({
    'GET /api/config': config({ server: server() }),
    'PUT /api/config': () => ({
      status: 422,
      body: { error: 'x', errors: [{ key: 'server.web_port', code: 'port_taken' }, { key: 'server.api_token', code: 'token_needed' }, { key: 'server.new', code: 'later' }] },
    }),
  })
  await open('/settings/service')
  await type('Θύρα', '80')
  field('Μόνο από αυτό το PC').click()
  await settle()
  expect(field('Διεύθυνση δικτύου').value).toBe('0.0.0.0')
  await save()
  const said = document.querySelector('footer [role=alert]')!.textContent
  expect(said).toContain('Θύρα: την έχει ήδη άλλο πρόγραμμα')
  expect(said).toContain('Κλειδί: χρειάζεται')
  expect(said).toContain('server.new: later')
  expect(field('Θύρα').value).toBe('80')
})

it('sends lists as lists', async () => {
  await mountApp({
    'GET /api/config': config({ ingestion: { settle_secs: 5, poll_secs: 10, max_concurrency: 2, stable_polls_min: 2, include_extensions: ['mp4'] } }),
    'PUT /api/config': { success: true },
  })
  await open('/settings/folders')
  await type('Τύποι αρχείων που μπαίνουν', 'mp4, .mov;mxf  ')
  await save()
  expect(sent()[0].ingestion.include_extensions).toEqual(['mp4', '.mov', 'mxf'])
  expect(sent()[0].ingestion).not.toHaveProperty('exclude_extensions')
})

const notices = (over: Record<string, unknown> = {}) => ({
  events: { job_failed: true, low_space: true, stopped: true, job_done: false },
  low_space_gb: 500,
  language: 'el',
  email: { enabled: true, host: 'mail.test', port: 587, security: 'starttls', user: 'u', from: 'a@test', to: ['b@test'], password_set: true, ...(over.email as object) },
  event_log: false,
  webhook: { enabled: false, url_set: false, secret_set: false, ...(over.webhook as object) },
  last: [],
})

it('warns that a password is forgotten when it would go to another server, and never keeps one in the page', async () => {
  await mountApp({ 'GET /api/v2/notifications': notices(), 'PUT /api/v2/notifications': notices() })
  await open('/settings/notices')
  expect(document.body.textContent).not.toContain('Άλλαξες πού πηγαίνει')
  await type('Server email', 'mail2.test')
  expect(document.body.textContent).toContain('Άλλαξες πού πηγαίνει')
  await type('Κωδικός', 'just-a-test')
  expect(document.body.textContent).not.toContain('Άλλαξες πού πηγαίνει')
  await save()
  expect(sent()[0]).toMatchObject({ email: { host: 'mail2.test', to: ['b@test'], password: 'just-a-test' } })
  expect(sent()[0].email).not.toHaveProperty('password_set')
  expect(sent()[0]).not.toHaveProperty('last')
  expect(field('Κωδικός').value).toBe('')
  // Untouched, it is not mentioned.
  await type('Χρήστης', 'v')
  await save()
  expect(sent()[1].email).not.toHaveProperty('password')
})

it('saves what was typed before it tries it, and says in plain words why it failed', async () => {
  await mountApp({
    'GET /api/v2/notifications': notices(),
    'PUT /api/v2/notifications': notices(),
    'POST /api/v2/notifications/test': { ok: false, error: 'login' },
  })
  await open('/settings/notices')
  await type('Από', 'c@test')
  button('Στείλε δοκιμή').click()
  await settle()
  expect(calls.filter((c) => c.path.includes('notifications') && c.method !== 'GET').map((c) => c.method)).toEqual(['PUT', 'POST'])
  expect(document.querySelector('.save [role=alert]')?.textContent).toContain('δεν δέχτηκε τον χρήστη ή τον κωδικό')
})

it('saves the notices with Ctrl+S, warns before they are lost, and keeps the focus on the page', async () => {
  await mountApp({
    'GET /api/v2/notifications': notices(),
    'PUT /api/v2/notifications': () => ({ status: 422, body: { errors: [{ key: 'email.host', code: 'required' }] } }),
  })
  await open('/settings/notices')
  await type('Από', 'd@test')
  const leaving = new Event('beforeunload', { cancelable: true })
  window.dispatchEvent(leaving)
  expect(leaving.defaultPrevented).toBe(true)
  // Another section says that something waits here.
  await open('/settings/look')
  expect(document.querySelector('nav [title="Έχεις αλλαγές που δεν σώθηκαν."]')).not.toBeNull()
  await open('/settings/notices')
  document.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyS', ctrlKey: true, bubbles: true }))
  await settle()
  const said = () => document.querySelector('.save [role=alert]')?.textContent
  expect(said()).toContain('λείπει')
  await type('Από', 'e@test')
  expect(said()).toBeUndefined()
  button('Άκυρο στις αλλαγές').focus()
  button('Άκυρο στις αλλαγές').click()
  await settle()
  expect(document.activeElement).not.toBe(document.body)
})

it('goes on with the keyboard after a new key and after a question', async () => {
  await mountApp({ 'PUT /api/config': () => ({ status: 409, body: { error: 'confirm_needed', lockout: ['api_token'] } }) })
  await open('/settings/service')
  button('Φτιάξε νέο κλειδί').focus()
  button('Φτιάξε νέο κλειδί').click()
  await settle()
  expect((document.activeElement as HTMLInputElement).value.length).toBeGreaterThan(20)
  button('Αποθήκευση').focus()
  button('Αποθήκευση').click()
  await settle()
  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
  await settle()
  expect(document.activeElement).toBe(button('Αποθήκευση'))
})

it('forgets the webhook and turns it off', async () => {
  const kept = notices({ webhook: { enabled: true, url_set: true, host: 'x.test' } })
  await mountApp({ 'GET /api/v2/notifications': kept, 'PUT /api/v2/notifications': notices() })
  await open('/settings/notices')
  // Typed and not saved: it goes with the address.
  await type('Μυστικό (προαιρετικό)', 'abc')
  button('Σβήσε την').click()
  await settle()
  const put = calls.find((c) => c.method === 'PUT')!
  expect(JSON.parse(put.body).webhook).toEqual({ enabled: false, url: '', secret: '' })
})

it('a hidden page listens for notices alone, and only when Windows may show them', async () => {
  const shown: { title: string; body?: string; silent?: boolean }[] = []
  class FakeNotification {
    static permission = 'granted'
    static requestPermission = async () => 'granted'
    onclick: (() => void) | null = null
    constructor(title: string, o: NotificationOptions) {
      shown.push({ title, body: o.body, silent: o.silent ?? undefined })
    }
    close() {}
  }
  vi.stubGlobal('Notification', FakeNotification)
  vi.stubGlobal('isSecureContext', true)
  vi.resetModules()
  localStorage.setItem('playout-transcode.notify', 'on')
  await mountApp()
  vi.useFakeTimers({ toFake: ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval'] })
  const see = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
  try {
    document.dispatchEvent(new Event('visibilitychange'))
    calls.length = 0
    await vi.advanceTimersByTimeAsync(60_000)
    expect(calls).toEqual([])
    expect(FakeEvents.last.url).toContain('only=notice')
    FakeEvents.last.say('notice', { id: 7, kind: 'job_failed', title: 'Απέτυχε', message: '<b>x</b>.mov' })
    expect(shown).toEqual([{ title: 'Απέτυχε', body: '<b>x</b>.mov', silent: true }])
    see.mockReturnValue('visible')
    document.dispatchEvent(new Event('visibilitychange'))
    expect(FakeEvents.last.url).not.toContain('only=')
  } finally {
    vi.useRealTimers()
    see.mockRestore()
    localStorage.removeItem('playout-transcode.notify')
  }
})
