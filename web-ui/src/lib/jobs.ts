/** What a job is doing, in words. */
import { isKey, t } from '../i18n'
import { stage } from './format'
import type { JobRecord } from '../composables/useEventStream'

export const cancelling = (job: JobRecord) => job.phase === 'cancel_requested' || !!job.cancel_requested

export function phaseOf(job: JobRecord): string {
  if (cancelling(job)) return t('queue.cancelling')
  const key = `phase.${job.phase}`
  return isKey(key) ? t(key) : (job.phase ?? '')
}

export function waitsFor(job: JobRecord, paused: boolean): string {
  if (job.priority === 'now') return t('queue.next')
  return paused ? t('queue.waitsResume') : stage(job.current_stage)
}
