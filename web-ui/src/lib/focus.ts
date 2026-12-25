import { nextTick } from 'vue'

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

/**
 * For a button that goes away or grey with the work it does: the focus comes
 * back to it, or to what is near, and not to the top of the page.
 */
export async function stayNear(work: () => unknown, near: () => HTMLElement | null | undefined) {
  const from = document.activeElement
  await work()
  await nextTick()
  await nextTick()
  if (document.activeElement && document.activeElement !== document.body) return
  if (from instanceof HTMLElement && from !== document.body && usable(from)) from.focus()
  else near()?.focus({ preventScroll: true })
}

/** Where the focus goes when the control that had it is off the page. */
export interface Place {
  /** `false` while there is nothing yet that could take it. */
  restore: () => boolean
}

const usable = (el: HTMLElement) => el.isConnected && !(el as HTMLButtonElement).disabled

/**
 * The control, or the same one of its row, or of the row that took its place.
 * A row says who it is in `data-row`. Without any the panel itself takes the
 * focus, so that the next Tab goes on from there and not from the top.
 */
export function placeOf(el: Element | null): Place | null {
  if (!(el instanceof HTMLElement) || el === document.body) return null
  const scope = el.closest<HTMLElement>('.card, main')
  const row = el.closest<HTMLElement>('[data-row]')
  const rows = () => [...(scope?.querySelectorAll<HTMLElement>('[data-row]') ?? [])]
  const controls = (of: HTMLElement) => [...of.querySelectorAll<HTMLElement>(FOCUSABLE)]
  const id = row?.dataset.row
  const at = row ? rows().indexOf(row) : -1
  /** Those before it, the nearest first: where a button with no row was. */
  const all = scope ? controls(scope) : []
  const before = row ? [] : all.slice(0, Math.max(0, all.indexOf(el))).reverse()
  const nth = row ? Math.max(0, controls(row).indexOf(el)) : 0
  return {
    restore() {
      if (usable(el)) {
        el.focus()
        return true
      }
      const now = rows()
      const same = now.find((r) => r.dataset.row === id)
      // Still there and busy: it is about to be free again.
      if (el.isConnected && (same || !row)) return false
      const next = id === undefined ? undefined : (same ?? now[Math.min(at, now.length - 1)])
      const those = next ? controls(next) : []
      const target = those[Math.min(nth, those.length - 1)] ?? before.find(usable) ?? scope
      if (!target?.isConnected) return true
      if (target === scope) scope.tabIndex = -1
      target.focus({ preventScroll: true })
      return true
    },
  }
}
