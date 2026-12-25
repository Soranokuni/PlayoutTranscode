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
  let row: HTMLElement | null = null

  function look() {
    const under = document.elementFromPoint(pointer.x, pointer.y)?.closest<HTMLElement>('[data-place]')
    const id = under?.dataset.place
    if (!under || !id || id === dragged.value) return void (target.value = null)
    const box = under.getBoundingClientRect()
    target.value = { id, after: pointer.y > box.top + box.height / 2 }
  }

  function scroll() {
    if (!dragged.value) return
    // The job has started, and its row went.
    if (!row?.isConnected) return stop()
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
    document.removeEventListener('pointermove', move)
    document.removeEventListener('pointerup', up)
    document.removeEventListener('pointercancel', stop)
  }
  function move(e: PointerEvent) {
    pointer = { x: e.clientX, y: e.clientY }
    look()
  }
  function up() {
    const to = target.value
    const id = dragged.value
    const there = row?.isConnected
    stop()
    if (id && to && there) drop(id, to.id, to.after)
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
      row = handle.closest('[data-place]')
      pointer = { x: e.clientX, y: e.clientY }
      dragged.value = id
      document.addEventListener('keydown', onKey, true)
      // Not on the handle: it goes with its row when the job starts.
      document.addEventListener('pointermove', move)
      document.addEventListener('pointerup', up)
      document.addEventListener('pointercancel', stop)
      frame = requestAnimationFrame(scroll)
    },
  }
}
