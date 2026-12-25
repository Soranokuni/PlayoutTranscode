/** Another file for a clip, as the service has it (§6l of its contract). */
import { ref, watch } from 'vue'
import { call } from '../api/call'
import { isKey, t } from '../i18n'
import type { AssetRecord } from './useEventStream'

export interface FileSide {
  duration_ms: number
  fps_num: number
  fps_den: number
  rating: string
  tp: string
  status: string
  current_path: string
  file_present: boolean
}
export interface Plan {
  seen: string
  old: FileSide
  new: FileSide
  trim: {
    fits: boolean
    whole_file: boolean
    in_ms: number
    out_ms: number
    after_in_ms: number | null
    after_out_ms: number | null
    can_clamp: boolean
  }
  subclips: {
    uuid: string
    display_name: string
    in_ms: number
    out_ms: number
    fits: boolean
    after_in_ms: number | null
    after_out_ms: number | null
    in_bin: boolean
  }[]
}
export interface Replacement {
  asset_uuid: string
  old_uuid: string
  replaced_at: string
  undo: { possible: boolean; reason: string | null }
}

export const replacePath = (uuid: string) => `/api/v2/assets/${encodeURIComponent(uuid)}/replace`

/** Off in the settings, and in a service that does not know of it. */
export const canReplace = ref(false)

/** What became of this clip's file, asked again whenever `changes` does. */
export function useReplacement(clip: () => AssetRecord, changes: () => unknown) {
  const replacement = ref<Replacement | null>(null)
  let seq = 0
  async function load() {
    const mine = ++seq
    const r = await call<{ enabled: boolean; replacement: Replacement | null }>(replacePath(clip().uuid))
    if (mine !== seq) return
    if (r.ok || r.status === 404) canReplace.value = r.data.enabled === true
    // No answer is no news.
    if (r.ok) replacement.value = r.data.replacement ?? null
  }
  watch(changes, load, { immediate: true })
  return { replacement, load }
}

/** Why the service said no, in words where there are any. */
export function whyNot(code: string): string {
  const key = `replace.no.${code}`
  return isKey(key) ? t(key) : code
}
