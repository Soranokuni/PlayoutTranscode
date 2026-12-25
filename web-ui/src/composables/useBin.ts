import { onUnmounted, ref, shallowRef, watch, type Ref } from 'vue'
import { apiFetch } from '../api/auth'
import { useStream, type AssetRecord } from './useEventStream'

/** The recycle bin, asked for only while it is on screen. */
export function useBin(on: Ref<boolean>) {
  const { assets } = useStream()
  const clips = shallowRef<AssetRecord[]>([])
  const known = ref(false)
  let seq = 0
  let timer = 0

  async function load() {
    const mine = ++seq
    const all: AssetRecord[] = []
    try {
      for (let total = Infinity; all.length < total; ) {
        const r = await apiFetch(`/api/recycle-bin?limit=1000&offset=${all.length}`)
        if (!r.ok || mine !== seq) return
        const page = (await r.json()) as AssetRecord[]
        total = Number(r.headers.get('X-Total-Count') ?? 0)
        all.push(...page)
        if (!page.length) break
      }
    } catch {
      return
    }
    if (mine !== seq) return
    clips.value = all
    known.value = true
  }

  // Whatever goes in or comes out changes the library too.
  watch(
    [on, assets],
    ([shown]) => {
      window.clearTimeout(timer)
      if (shown) timer = window.setTimeout(load, known.value ? 300 : 0)
    },
    { immediate: true },
  )
  onUnmounted(() => {
    seq++
    window.clearTimeout(timer)
  })
  return { clips, known, load }
}
