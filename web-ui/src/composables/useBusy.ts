import { ref } from 'vue'

/** Rows with a request on its way: each its own, so they do not fight. */
export function useBusy() {
  const busy = ref(new Set<string>())
  async function run(id: string, action: () => unknown) {
    if (busy.value.has(id)) return
    busy.value = new Set(busy.value).add(id)
    try {
      await action()
    } finally {
      const next = new Set(busy.value)
      next.delete(id)
      busy.value = next
    }
  }
  return { busy, run }
}
