/**
 * What the `error_category` of a failed job means, in the words of an operator.
 *
 * The texts are `error.<code>` and `error.<code>.hint` in `src/i18n`. Keep them
 * in step with §5.2 of PLAYOUT-CLIENT-DOCUMENTATION: a new category on the
 * server gets its texts in the same commit.
 */
import { isKey, t } from '../i18n'

export interface ErrorCategoryInfo {
  label: string
  /** What it means or what to do. */
  hint: string
  /** The conversion succeeded, so a finished file that nothing uses is in
   *  `<target>\quarantine\`. */
  quarantined: boolean
}

const QUARANTINED = ['db_mark_ready_failed', 'sidecar_write_failed']

/** A code this page does not know is shown as it is, never as nothing. */
export function describeErrorCategory(code?: string | null): ErrorCategoryInfo {
  if (!code) return { label: t('error.unknown'), hint: '', quarantined: false }
  const label = `error.${code}`
  const hint = `error.${code}.hint`
  return {
    label: isKey(label) ? t(label) : code,
    hint: isKey(hint) ? t(hint) : '',
    quarantined: QUARANTINED.includes(code),
  }
}
