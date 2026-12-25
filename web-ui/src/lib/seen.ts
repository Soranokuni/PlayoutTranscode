/** Clips whose warning somebody has read in this browser. */
import { ref } from 'vue'

const KEY = 'playout-transcode.seen'
/** They only matter while the job is in the history of five days. */
const MOST = 500

function stored(): string[] {
  try {
    const kept: unknown = JSON.parse(localStorage.getItem(KEY) ?? '[]')
    return Array.isArray(kept) ? kept.filter((x) => typeof x === 'string') : []
  } catch {
    return []
  }
}

const list = ref(stored())
export const hasSeen = (uuid: string) => list.value.includes(uuid)

export function markSeen(uuid: string) {
  if (hasSeen(uuid)) return
  list.value = [...list.value, uuid].slice(-MOST)
  try {
    localStorage.setItem(KEY, JSON.stringify(list.value))
  } catch {
    /* no storage: until the page closes */
  }
}
