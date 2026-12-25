/** Moving a waiting job, and seeing it moved before the service has answered. */
import { nextTick, ref, type Ref } from 'vue'
import { call } from '../api/call'
import { t } from '../i18n'
import { fileName } from '../lib/format'
import { toast } from '../lib/toast'
import { useStream, type JobRecord } from './useEventStream'

export function useQueueOrder(queued: Ref<JobRecord[]>, order: Ref<string[]>, moving: Ref<number>) {
  const { fetchQueueOrder } = useStream()
  /** For a screen reader: where the job is now. */
  const said = ref('')
  // One after the other: with a key held down, a later answer must not be
  // passed by an earlier one.
  let last: Promise<unknown> = Promise.resolve()

  const movable = () => queued.value.filter((j) => j.priority !== 'now')

  /** `to` counts among the jobs that can move. */
  function moveTo(id: string, to: number) {
    const all = movable()
    const from = all.findIndex((j) => j.id === id)
    const target = Math.min(all.length - 1, Math.max(0, to))
    if (from < 0 || target === from) return
    const next = all[target]!
    const where = target < from ? { before: next.id } : { after: next.id }

    const ids = queued.value.map((j) => j.id).filter((x) => x !== id)
    ids.splice(ids.indexOf(next.id) + (target < from ? 0 : 1), 0, id)
    order.value = ids
    moving.value++
    void nextTick(() => {
      said.value = t('queue.placed', { name: fileName(all[from]!.input_path), n: target + 1, all: all.length })
    })
    last = last.then(async () => {
      const r = await call<{ order: string[] }>(`/api/v2/jobs/${encodeURIComponent(id)}/place`, { method: 'PUT', body: where })
      moving.value--
      // Refused, too: the list goes back to what the service has.
      if (!moving.value) {
        const now = Array.isArray(r.data.order) ? r.data.order : await fetchQueueOrder()
        if (now && !moving.value) order.value = now
      }
      if (r.ok) return
      if (r.error === 'not_waiting' || r.status === 404) toast('info', t('queue.notWaiting'))
      else toast('error', t('common.failed'), r.error)
    })
  }

  const move = (id: string, by: number) => moveTo(id, movable().findIndex((j) => j.id === id) + by)
  /** Beside another job, as it was dropped there. */
  function moveBeside(id: string, other: string, after: boolean) {
    const all = movable()
    const from = all.findIndex((j) => j.id === id)
    const at = all.findIndex((j) => j.id === other)
    if (from < 0 || at < 0 || id === other) return
    moveTo(id, at + (after ? 1 : 0) - (from < at ? 1 : 0))
  }

  return { said, move, moveTo, moveBeside }
}
