import { t } from '../i18n'
import { clock, number } from './format'
import type { AssetRecord } from '../composables/useEventStream'

export type MarkKind = 'black' | 'silence' | 'freeze'
export interface Mark {
  kind: MarkKind
  from: number
  to: number
  /** «Μαύρο 4,0″ στο 0:00». */
  label: string
}

/** 4,0″ for a moment, 1:15 for longer. */
export const lasts = (ms: number) => (ms < 60_000 ? `${number(ms / 1000, 1)}″` : clock(ms))

/** What was found in the file, from its start. Empty also when nobody looked. */
export function marksOf(a: AssetRecord): Mark[] {
  const all = (['black', 'silence', 'freeze'] as const).flatMap((kind) =>
    (a.analysis?.[kind] ?? []).map(([from, to]) => ({
      kind,
      from,
      to,
      label: t(`mark.${kind}`, { long: lasts(to - from), at: clock(from) }),
    })),
  )
  return all.sort((x, y) => x.from - y.from)
}
