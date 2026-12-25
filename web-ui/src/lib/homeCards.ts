/** Which cards the home page shows. What runs and what needs somebody always do. */
import { ref } from 'vue'

export const CARDS = ['queue', 'space', 'speed', 'done'] as const
export type Card = (typeof CARDS)[number]

const KEY = 'playout-transcode.home'
const FIRST: Record<Card, boolean> = { queue: true, space: true, speed: false, done: true }

function stored(): Record<Card, boolean> {
  try {
    const kept = JSON.parse(localStorage.getItem(KEY) ?? '{}') as Partial<Record<Card, unknown>>
    return Object.fromEntries(CARDS.map((c) => [c, typeof kept[c] === 'boolean' ? kept[c] : FIRST[c]])) as Record<Card, boolean>
  } catch {
    return { ...FIRST }
  }
}

export const cards = ref(stored())

export function showCard(card: Card, on: boolean) {
  cards.value = { ...cards.value, [card]: on }
  try {
    localStorage.setItem(KEY, JSON.stringify(cards.value))
  } catch {
    /* no storage: until the page closes */
  }
}
