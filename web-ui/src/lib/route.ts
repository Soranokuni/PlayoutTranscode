/** Which page is open, kept in the address so that a reload stays there. */
import { computed, ref } from 'vue'

export const PAGES = ['home', 'library', 'queue', 'settings'] as const
export type PageId = (typeof PAGES)[number]
const SECTIONS = ['folders', 'quality', 'service', 'notices', 'look', 'database', 'log'] as const
export type SettingsSection = (typeof SECTIONS)[number]

const parts = ref<string[]>([])
function read() {
  parts.value = location.hash.replace(/^#\/?/, '').split('/')
}
if (typeof location !== 'undefined') {
  read()
  window.addEventListener('hashchange', read)
}

export const page = computed<PageId>(() => PAGES.find((p) => p === parts.value[0]) ?? 'home')
export const section = computed<SettingsSection>(
  () => (page.value === 'settings' && SECTIONS.find((s) => s === parts.value[1])) || 'folders',
)

/** What follows the page in the address, such as what the library shows. */
export const part = computed(() => parts.value[1] ?? '')
/** The one thing that is open there, such as a clip. */
export const item = computed(() => parts.value[2] ?? '')

export function go(to: PageId, part?: string) {
  location.hash = part ? `/${to}/${part}` : `/${to}`
  read()
}

/** The same page with something else open: not a step to go back to. */
export function show(part: string, item = '') {
  history.replaceState(history.state, '', `#/${page.value}/${part}${item ? `/${item}` : ''}`)
  read()
}
