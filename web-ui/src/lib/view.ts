import { ref } from 'vue'

export type View = 'cards' | 'list'
const STORAGE_KEY = 'playout-transcode.view'

function stored(): View {
  try {
    return localStorage.getItem(STORAGE_KEY) === 'list' ? 'list' : 'cards'
  } catch {
    return 'cards'
  }
}

/** How the library is shown on this computer. */
export const view = ref<View>(stored())

export function setView(to: View) {
  view.value = to
  try {
    localStorage.setItem(STORAGE_KEY, to)
  } catch {
    /* no storage: until the page closes */
  }
}
