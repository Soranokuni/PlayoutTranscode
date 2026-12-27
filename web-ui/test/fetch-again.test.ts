import { createServer, type RequestListener, type Server } from 'node:http'
import type { AddressInfo } from 'node:net'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
// @vitest-environment node
import { fetchAgain } from '../scripts/fetch-again.mjs'

let server: Server
let asked = 0

/** Answers the first request with the first of `answers`, and so on; the last one stays. */
async function serve(...answers: RequestListener[]) {
  server = createServer((req, res) => answers[Math.min(asked++, answers.length - 1)]!(req, res))
  await new Promise<void>((up) => server.listen(0, '127.0.0.1', up))
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}/file`
}
const status = (code: number, body = ''): RequestListener => (_, res) => void res.writeHead(code).end(body)
const cut: RequestListener = (req) => void req.socket.destroy()
const half: RequestListener = (req, res) => {
  res.writeHead(200, { 'content-length': '100' }).write('half')
  setTimeout(() => req.socket.destroy(), 20)
}

beforeEach(() => {
  asked = 0
  vi.spyOn(console, 'error').mockImplementation(() => {})
})
afterEach(() => new Promise((down) => server.close(down)))

it('asks again after a 503, a connection that is cut, and half a file', async () => {
  const url = await serve(status(503), cut, half, status(200, 'whole'))
  expect((await fetchAgain(url, [1, 1, 1])).toString()).toBe('whole')
  expect(asked).toBe(4)
})

it('gives up when the trouble stays', async () => {
  const url = await serve(status(503))
  await expect(fetchAgain(url, [1, 1])).rejects.toThrow('HTTP 503')
  expect(asked).toBe(3)
})

it('takes a 404 for an answer, also after a 503', async () => {
  const url = await serve(status(503), status(404), status(200))
  await expect(fetchAgain(url, [1, 1, 1])).rejects.toThrow('HTTP 404')
  expect(asked).toBe(2)
})
