/** Notifications of Windows, shown by this browser. Off until somebody turns
 *  them on, and only for as long as a page is open. */
import { ref } from 'vue'

const KEY = 'playout-transcode.notify'

/** Browsers give them to an address of this computer or to https only. */
export const canNotify = typeof Notification !== 'undefined' && (typeof isSecureContext === 'undefined' || isSecureContext)

function stored(): boolean {
  try {
    return localStorage.getItem(KEY) === 'on'
  } catch {
    return false
  }
}

const wanted = ref(stored())
/** Asked for here, and allowed by the browser. */
export const notifying = () => canNotify && wanted.value && Notification.permission === 'granted'

export async function setNotifying(on: boolean): Promise<'on' | 'off' | 'refused'> {
  const allowed = on && canNotify && (await Notification.requestPermission()) === 'granted'
  wanted.value = allowed
  try {
    localStorage.setItem(KEY, allowed ? 'on' : 'off')
  } catch {
    /* no storage: until the page closes */
  }
  return allowed ? 'on' : on ? 'refused' : 'off'
}

export interface Notice {
  id: number | string
  kind: string
  title: string
  message: string
}

export function notify(n: Notice) {
  if (!notifying()) return
  // Two open pages show it once. Never a sound: it may be next to a studio.
  const shown = new Notification(n.title, { body: n.message, tag: `playout-transcode-${n.id}`, silent: true })
  shown.onclick = () => {
    window.focus()
    location.hash = '/home'
    shown.close()
  }
}
