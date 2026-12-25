/** `navigator.clipboard` exists only on a secure page, and the service is also
 *  opened by its address on the network. */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    const had = document.activeElement as HTMLElement | null
    const field = document.createElement('textarea')
    field.value = text
    field.style.cssText = 'position:fixed;opacity:0'
    document.body.append(field)
    field.select()
    let ok = false
    try {
      ok = document.execCommand('copy')
    } catch {
      /* not allowed here */
    }
    field.remove()
    had?.focus()
    return ok
  }
}
