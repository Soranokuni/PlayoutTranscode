import { computed, ref, watchEffect } from 'vue'

export type ThemeChoice = 'dark' | 'light' | 'system'
const STORAGE_KEY = 'playout-transcode.theme'

function stored(): ThemeChoice {
  try {
    const v = localStorage.getItem(STORAGE_KEY)
    return v === 'light' || v === 'system' ? v : 'dark'
  } catch {
    return 'dark'
  }
}

export const themeChoice = ref<ThemeChoice>(stored())
const windowsIsLight = ref(false)
export const theme = computed(() =>
  themeChoice.value === 'system' ? (windowsIsLight.value ? 'light' : 'dark') : themeChoice.value,
)

export function setTheme(value: ThemeChoice) {
  themeChoice.value = value
  try {
    localStorage.setItem(STORAGE_KEY, value)
  } catch {
    /* no storage: until the page closes */
  }
}

export function startTheme() {
  const query = window.matchMedia('(prefers-color-scheme: light)')
  windowsIsLight.value = query.matches
  query.addEventListener('change', (e) => (windowsIsLight.value = e.matches))
  watchEffect(() => {
    document.body.className = `${theme.value}-theme`
    document
      .querySelector('meta[name="theme-color"]')
      ?.setAttribute('content', theme.value === 'light' ? '#f1f5f9' : '#090d16')
  })
}
