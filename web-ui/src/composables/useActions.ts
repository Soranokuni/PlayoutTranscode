/**
 * What the buttons do, with the answer on screen whichever page is open.
 * `App` makes one of these around the one event stream.
 */
import { computed, inject, ref, watch, type InjectionKey } from 'vue'
import { t, type Key } from '../i18n'
import { toast } from '../lib/toast'
import type { EventStream, JobPriority } from './useEventStream'

export interface Question {
  title: string
  body: string
  detail?: string
  label: string
  run: () => Promise<unknown>
}

export type Actions = ReturnType<typeof createActions>
export const actionsKey: InjectionKey<Actions> = Symbol('actions')

export function useActions(): Actions {
  const actions = inject(actionsKey)
  if (!actions) throw new Error('No actions are provided')
  return actions
}

export function createActions(stream: EventStream) {
  const { jobs, serviceStatus } = stream
  const question = ref<Question | null>(null)
  /** A start, a stop, or a change of the limit is on its way. */
  const serviceBusy = ref(false)
  const queueBusy = ref(false)
  const retryingAll = ref(false)

  const count = (state: string) => [...jobs.value.values()].filter((j) => j.state === state).length
  const runningCount = computed(() => count('Processing'))
  const waitingCount = computed(() => count('Pending'))
  const failedCount = computed(() => count('Failed'))
  const paused = computed(() => serviceStatus.value?.queue?.paused ?? false)

  function said(ok: boolean, good: Key | null, bad: Key, why?: string) {
    if (ok) {
      if (good) toast('success', t(good))
    } else toast('error', t(bad), why || t('common.noAnswer'))
    return ok
  }

  async function service<T>(work: () => Promise<T>): Promise<T | undefined> {
    if (serviceBusy.value) return undefined
    serviceBusy.value = true
    try {
      return await work()
    } finally {
      serviceBusy.value = false
    }
  }

  const start = () =>
    service(async () => {
      const r = await stream.startService()
      said(!!r?.success, null, 'service.startFailed', r?.error)
    })

  const restart = () =>
    service(async () => {
      const stopped = await stream.stopService()
      if (!stopped || stopped.error) return said(false, null, 'service.stopFailed', stopped?.error)
      if (!(await stream.waitForStopped())) return said(false, null, 'service.stillStopping', ' ')
      const r = await stream.startService()
      return said(!!r?.success, null, 'service.startFailed', r?.error)
    })

  const stop = () =>
    service(async () => {
      const r = await stream.stopService()
      said(!!r && !r.error, null, 'service.stopFailed', r?.error)
    })

  /** Nothing runs then, so there is nothing to ask about first. */
  const stopWaiting = stop

  const lost = () =>
    runningCount.value ? t('confirm.stop.busy', { n: runningCount.value }) : t('confirm.stop.idle')

  function askStop() {
    question.value = {
      title: t('confirm.stop.title'),
      body: lost(),
      detail: t('confirm.stop.detail'),
      label: t('confirm.stop.ok'),
      run: stop,
    }
  }

  function askRestart() {
    question.value = {
      title: t('confirm.restart.title'),
      body: lost(),
      detail: t('confirm.restart.detail'),
      label: t('confirm.restart.ok'),
      run: restart,
    }
  }

  const fullSpeed = () =>
    service(async () => {
      const r = await stream.releaseAirGuard()
      if (r?.error === 'aether_is_on_air') toast('warning', t('notice.onAirAgain'))
      else said(!!r?.success, null, 'common.failed', r?.error)
    })

  const catchUp = (on: boolean) =>
    service(async () => {
      const r = await stream.setCatchUp(on)
      said(!!r?.success, null, 'common.failed', r?.error)
    })

  async function pauseQueue(value: boolean) {
    if (queueBusy.value) return
    queueBusy.value = true
    try {
      const r = await stream.setQueuePaused(value)
      said(!!r?.success, null, 'common.failed', r?.error)
    } finally {
      queueBusy.value = false
    }
  }

  async function setPriority(id: string, priority: JobPriority) {
    try {
      const r = await stream.setJobPriority(id, priority)
      said(!!r?.success, null, 'common.failed', r?.error)
    } catch (e) {
      said(false, null, 'common.failed', e instanceof Error ? e.message : String(e))
    }
  }

  async function retry(id: string) {
    const r = await stream.retryJob(id)
    said(r.success, 'queue.retrying', 'common.failed', r.error)
  }

  async function cancel(id: string) {
    const r = await stream.cancelJob(id)
    said(r.success, 'queue.cancelStarted', 'common.failed', r.error)
  }

  /** The record only, never media, so it does not ask first. */
  async function dismiss(id: string) {
    const r = await stream.dismissJob(id)
    said(r.success, null, 'common.failed', r.error)
  }

  async function clearFailed() {
    const r = await stream.dismissFinishedJobs('failed')
    if (r.error) said(false, null, 'common.failed', r.error)
    else toast('success', t('queue.cleared', { n: r.dismissed }))
  }

  async function retryAll() {
    retryingAll.value = true
    const r = await stream.retryAllFailed().finally(() => (retryingAll.value = false))
    const gone = r.source_missing ? t('queue.sourceGone', { n: r.source_missing }) : undefined
    if (r.submitted) toast(r.errors ? 'warning' : 'success', t('queue.requeued', { n: r.submitted }), gone)
    else if (r.errors) toast('error', t('common.failed'), gone)
    else toast('info', gone ?? t('queue.nothingToRetry'))
  }

  function askRetryAll() {
    question.value = {
      title: t('confirm.retryAll.title'),
      body: t('confirm.retryAll.body', { n: failedCount.value }),
      detail: t('confirm.retryAll.detail'),
      label: t('confirm.retryAll.ok'),
      run: retryAll,
    }
  }

  async function downloadFfmpeg() {
    const r = await stream.downloadFFmpeg()
    if (!r?.success) toast('warning', t('ffmpeg.busy'))
  }

  watch(stream.downloadResult, (r) => {
    if (r) toast(r.ok ? 'success' : 'error', t(r.ok ? 'ffmpeg.ok' : 'ffmpeg.failed'), r.why)
  })

  return {
    question, serviceBusy, queueBusy, retryingAll,
    runningCount, waitingCount, failedCount, paused,
    start, stopWaiting, askStop, askRestart, fullSpeed, catchUp, pauseQueue,
    setPriority, retry, cancel, dismiss, clearFailed, askRetryAll, downloadFfmpeg,
  }
}
