/**
 * The body of `url`. Trouble that passes (HTTP 5xx, a connection that is cut or
 * says nothing) is tried again after each of `waits`, in milliseconds. Any other
 * answer, a 404 for one, is final at once.
 */
export async function fetchAgain(url, waits = [2000, 5000, 15000]) {
  for (let i = 0; ; i++) {
    let trouble
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(30000) })
      if (r.ok) return Buffer.from(await r.arrayBuffer())
      trouble = new Error(`${url}: HTTP ${r.status}`)
      if (r.status < 500) i = waits.length
    } catch (e) {
      trouble = new Error(`${url}: ${e.cause?.message ?? e.message}`)
    }
    if (i >= waits.length) throw trouble
    console.error(`${trouble.message}, trying again`)
    await new Promise((done) => setTimeout(done, waits[i]))
  }
}
