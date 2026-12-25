/**
 * Greek and English. Greek is the source of the keys, so the compiler refuses a
 * key that one of the two does not have.
 *
 * Never translated: names of files, folders and clips, the log, and what the
 * service says about a fault it has no code for.
 */
import { computed, ref } from 'vue'
import { el } from './el'
import { en } from './en'

export type Lang = 'el' | 'en'
export type Key = keyof typeof el
export type Params = Record<string, string | number>

const STORAGE_KEY = 'playout-transcode.lang'
const TEXTS: Record<Lang, Record<Key, string>> = { el, en }

function stored(): Lang {
  try {
    return localStorage.getItem(STORAGE_KEY) === 'en' ? 'en' : 'el'
  } catch {
    return 'el'
  }
}

export const lang = ref<Lang>(stored())
export const locale = computed(() => (lang.value === 'el' ? 'el-GR' : 'en-GB'))

function markDocument() {
  if (typeof document !== 'undefined') document.documentElement.lang = lang.value
}
markDocument()

export function setLang(value: Lang) {
  lang.value = value
  markDocument()
  try {
    localStorage.setItem(STORAGE_KEY, value)
  } catch {
    /* no storage: until the page closes */
  }
}

/** `{name}` takes a parameter. `one | many` goes by the parameter `n`. */
export function t(key: Key, params: Params = {}): string {
  let text = TEXTS[lang.value][key]
  const cut = text.indexOf(' | ')
  if (cut >= 0 && 'n' in params) text = Number(params.n) === 1 ? text.slice(0, cut) : text.slice(cut + 3)
  return text.replace(/\{(\w+)\}/g, (all, name: string) => (name in params ? String(params[name]) : all))
}

export function isKey(key: string): key is Key {
  return Object.prototype.hasOwnProperty.call(el, key)
}
