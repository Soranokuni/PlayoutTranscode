import { computed, onUnmounted, ref, shallowRef } from 'vue'
import { apiFetch } from '../api/auth'

/** One page of a table that the service filters, searches and cuts. */
export function usePagedTable<Row>(path: string, filterName: string, onError: (why: string) => void) {
  const filter = ref('all')
  const search = ref('')
  const limit = ref(25)
  const offset = ref(0)
  const rows = shallowRef<Row[]>([])
  const total = ref(0)
  const loading = ref(false)
  let last = 0
  let timer = 0

  async function load() {
    // Quick paging sends overlapping requests; only the newest answer counts.
    const mine = ++last
    loading.value = true
    try {
      const query = new URLSearchParams({
        [filterName]: filter.value,
        search: search.value.trim(),
        limit: String(limit.value),
        offset: String(offset.value),
      })
      const r = await apiFetch(`${path}?${query}`)
      if (!r.ok) throw new Error(`HTTP ${r.status}`)
      const page = (await r.json()) as { items: Row[]; total: number }
      if (mine !== last) return
      rows.value = page.items
      total.value = page.total
      // The last row of the last page went away, and the page with it.
      if (!page.items.length && offset.value > 0) step(-1)
    } catch (e) {
      if (mine === last) onError(e instanceof Error ? e.message : String(e))
    } finally {
      if (mine === last) loading.value = false
    }
  }

  function first() {
    window.clearTimeout(timer)
    offset.value = 0
    return load()
  }
  function typed() {
    window.clearTimeout(timer)
    timer = window.setTimeout(first, 300)
  }
  function step(by: 1 | -1) {
    offset.value = Math.max(0, offset.value + by * limit.value)
    void load()
  }
  onUnmounted(() => window.clearTimeout(timer))

  return {
    filter, search, limit, rows, total, loading, load, first, typed, step,
    from: computed(() => (total.value ? offset.value + 1 : 0)),
    to: computed(() => Math.min(offset.value + limit.value, total.value)),
  }
}
