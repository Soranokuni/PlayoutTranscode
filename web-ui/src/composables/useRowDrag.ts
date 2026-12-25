/** A row dragged by its handle, with a line where it would land. */
import { onUnmounted, ref } from 'vue'

/** This near to the edge of what scrolls, it scrolls. */
const EDGE = 48

export function useRowDrag(drop: (id: string, other: string, after: boolean) => void) {
  const dragged = ref('')
  const target = ref<{ id: string; after: boolean } | null>(null)
  let pointer = { x: 0, y: 0 }
  let frame = 0
  let scroller: HTMLElement | null = null

  function look() {
    const row = document.elementFromPoint(pointer.x, pointer.y)?.closest<HTMLElement>('[data-place]')
    const id = row?.dataset.place
    if (!row || !id || id === dragged.value) return void (target.value = null)
    const box = row.getBoundingClientRect()
    target.value = { id, after: pointer.y > box.top + box.height / 2 }
  }

  function scroll() {
    if (!dragged.value) return
    if (scroller) {
      const box = scroller.getBoundingClientRect()
      const by = pointer.y < box.top + EDGE ? -8 : pointer.y > box.bottom - EDGE ? 8 : 0
      if (by) {
        scroller.scrollTop += by
        look()
      }
    }
    frame = requestAnimationFrame(scroll)
  }

  function stop() {
    cancelAnimationFrame(frame)
    dragged.value = ''
    target.value = null
    document.removeEventListener('keydown', onKey, true)
  }
  function onKey(e: KeyboardEvent) {
    if (e.key !== 'Escape') return
    e.preventDefault()
    e.stopPropagation()
    stop()
  }
  onUnmounted(stop)

  return {
    dragged,
    target,
    down(e: PointerEvent, id: string) {
      if (e.button !== 0) return
      const handle = e.currentTarget as HTMLElement
      handle.setPointerCapture(e.pointerId)
      scroller = handle.closest('main')
      pointer = { x: e.clientX, y: e.clientY }
      dragged.value = id
      document.addEventListener('keydown', onKey, true)
      frame = requestAnimationFrame(scroll)
    },
    move(e: PointerEvent) {
      if (!dragged.value) return
      pointer = { x: e.clientX, y: e.clientY }
      look()
    },
    up() {
      const to = target.value
      const id = dragged.value
      stop()
      if (id && to) drop(id, to.id, to.after)
    },
    cancel: stop,
  }
}
