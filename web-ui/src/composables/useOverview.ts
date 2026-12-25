import { onMounted, onUnmounted, ref } from 'vue'
import { apiFetch } from '../api/auth'

interface Space {
  free_bytes: number
  total_bytes: number
}
/** `GET /api/v2/overview`. Null is "nobody can say", which is not zero. */
export interface Overview {
  target: Space | null
  watch: (Space & { same_volume: boolean }) | null
  fill: { bytes: number | null; days: number; per_day: number | null; days_left: number | null }
  bin: { assets: number; bytes: number | null }
  hours: { start: string; media_ms: number; work_ms: number; speed: number | null }[]
}

/** The service works it out at most once a minute. */
const EVERY_MS = 60_000

/** Asked for only while the page is on screen. */
export function useOverview() {
  const overview = ref<Overview | null>(null)
  const failed = ref(false)
  let timer = 0
  let gone = false

  async function ask() {
    window.clearTimeout(timer)
    if (gone || document.visibilityState === 'hidden') return
    try {
      const r = await apiFetch('/api/v2/overview')
      if (r.ok) overview.value = (await r.json()) as Overview
      failed.value = !r.ok
    } catch {
      failed.value = true
    }
    window.clearTimeout(timer)
    if (!gone) timer = window.setTimeout(ask, EVERY_MS)
  }

  onMounted(() => {
    void ask()
    document.addEventListener('visibilitychange', ask)
  })
  onUnmounted(() => {
    gone = true
    window.clearTimeout(timer)
    document.removeEventListener('visibilitychange', ask)
  })
  return { overview, failed }
}
