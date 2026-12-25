const FOCUSABLE =
  'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), summary, [href], [tabindex]:not([tabindex="-1"])'

/** Tab goes round inside a dialog instead of walking into the page behind it. */
export function keepFocusInside(e: KeyboardEvent, panel: HTMLElement) {
  if (e.key !== 'Tab') return
  const all = [...panel.querySelectorAll<HTMLElement>(FOCUSABLE)]
  const first = all[0]
  const last = all[all.length - 1]
  if (!first || !last) return
  const active = document.activeElement
  if (e.shiftKey && (active === first || !panel.contains(active))) {
    e.preventDefault()
    last.focus()
  } else if (!e.shiftKey && (active === last || !panel.contains(active))) {
    e.preventDefault()
    first.focus()
  }
}
