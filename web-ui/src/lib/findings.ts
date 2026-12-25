/**
 * What the quality check found, in the words of an operator. The texts are
 * `qc.<code>` and `qc.<code>.hint` in `src/i18n`.
 */
import { isKey, t } from '../i18n'
import type { AssetRecord, Finding } from '../composables/useEventStream'

export interface Said {
  what: string
  why: string
}

/** A code this page does not know is said as the service said it. */
export function sayFinding(f: Pick<Finding, 'code'> & Partial<Finding>): Said {
  const key = `qc.${f.code}`
  const hint = `qc.${f.code}.hint`
  const measured = f.measured ? ` (${f.measured})` : ''
  return {
    what: isKey(key) ? t(key) + measured : f.message || f.code,
    why: isKey(hint) ? t(hint) : '',
  }
}

/** Why a clip is not `ready`: the first fault of the check, or the verdict the
 *  service recorded. Null when nothing says it. */
export function faultOf(a: AssetRecord | undefined): Finding | null {
  if (!a || a.status !== 'error') return null
  const found = a.qc_report?.findings?.find((f) => f.severity === 'error')
  if (found) return found
  const code = a.warnings?.find((w) => isKey(`qc.${w}`)) ?? a.warnings?.[0]
  return code ? { code, severity: 'error', message: code } : null
}
