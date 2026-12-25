import { nextTick, onUnmounted, watch, type Ref } from 'vue'
import { keepFocusInside, placeOf, type Place } from '../lib/focus'

/**
 * Esc and Tab are handled at the document, not on the panel: the panel-level
 * `@keydown.esc` only fired while focus was inside it, so a click on the
 * backdrop's edge left Esc dead, and Tab walked straight out of the "modal"
 * into the page behind it.
 *
 * Focus lands on `first`, which is never a destructive button: a stray Return
 * must not be the thing that stops a bulk ingest. On close it goes back to the
 * control that opened the dialog, or to the row after the one that is gone.
 */
export function useModal(
  open: () => boolean,
  panel: Ref<HTMLElement | null>,
  first: () => HTMLElement | null | undefined,
  cancel: () => void,
) {
  let opener: Place | null = null

  function onKeydown(e: KeyboardEvent) {
    if (!open()) return
    if (e.key === 'Escape') {
      e.preventDefault()
      cancel()
      return
    }
    if (panel.value) keepFocusInside(e, panel.value)
  }

  watch(
    open,
    async (now) => {
      if (now) {
        opener = placeOf(document.activeElement)
        document.addEventListener('keydown', onKeydown)
        await nextTick()
        first()?.focus()
      } else {
        document.removeEventListener('keydown', onKeydown)
        const back = opener
        opener = null
        await nextTick()
        back?.restore()
      }
    },
    { immediate: true },
  )
  onUnmounted(() => document.removeEventListener('keydown', onKeydown))
}
