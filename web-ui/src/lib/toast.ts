import { shallowRef } from 'vue'

export type ToastKind = 'success' | 'info' | 'warning' | 'error'
export interface Toast {
  id: number
  kind: ToastKind
  title: string
  detail?: string
  action?: { label: string; run: () => void }
}

export const toasts = shallowRef<Toast[]>([])
let last = 0
const timers = new Map<number, ReturnType<typeof setTimeout>>()

/** A failure stays longer: it is the one a person has to read. */
const STAYS_MS: Record<ToastKind, number> = { success: 4000, info: 5000, warning: 7000, error: 10_000 }

export function toast(kind: ToastKind, title: string, detail?: string, action?: Toast['action']) {
  const id = ++last
  toasts.value = [...toasts.value.slice(-3), { id, kind, title, detail, action }]
  holdToast(id, false)
  return id
}

export function closeToast(id: number) {
  clearTimeout(timers.get(id))
  timers.delete(id)
  toasts.value = toasts.value.filter((x) => x.id !== id)
}

/** While the pointer or the keyboard is on it, it does not leave. */
export function holdToast(id: number, held: boolean) {
  clearTimeout(timers.get(id))
  const item = toasts.value.find((x) => x.id === id)
  if (held || !item) return
  timers.set(id, setTimeout(() => closeToast(id), STAYS_MS[item.kind] + (item.action ? 3000 : 0)))
}
