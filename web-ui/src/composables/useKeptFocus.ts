import { onMounted, onUnmounted, onUpdated, type Ref } from 'vue'
import { placeOf, type Place } from '../lib/focus'

/**
 * For a list whose rows move, change and leave by themselves: whoever works
 * with the keyboard stays where they were, instead of at the top of the page.
 * `everywhere`: also what is in no row, such as a button that has done its work.
 */
export function useKeptFocus(root: Ref<HTMLElement | null>, everywhere = false) {
  let place: Place | null = null

  function onFocus(e: FocusEvent) {
    const el = e.target as HTMLElement
    place = root.value?.contains(el) && (everywhere || el.closest('[data-row]')) ? placeOf(el) : null
  }
  // A click on nothing takes the focus away on purpose.
  function onPointer(e: Event) {
    if (!(e.target as Element).closest?.('button, input, select, summary')) place = null
  }

  onUpdated(() => {
    const active = document.activeElement
    if (place && (!active || active === document.body)) place.restore()
  })
  onMounted(() => {
    document.addEventListener('focusin', onFocus)
    document.addEventListener('pointerdown', onPointer)
  })
  onUnmounted(() => {
    document.removeEventListener('focusin', onFocus)
    document.removeEventListener('pointerdown', onPointer)
  })
}
