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
