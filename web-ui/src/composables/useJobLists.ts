import { computed, onUnmounted, ref, watch } from 'vue'
import { useStream, type JobPriority, type JobRecord } from './useEventStream'

const RANK: Record<JobPriority, number> = { now: 0, high: 1, normal: 2, low: 3 }
const rank = (job: JobRecord) => RANK[job.priority ?? 'normal']

/** The jobs by what they are doing, and the waiting ones in the order they start. */
export function useJobLists() {
  const { jobs, fetchQueueOrder } = useStream()

  // Only the service knows the order in which the waiting files will start.
  const order = ref<string[]>([])
  const waitingKey = computed(() =>
    [...jobs.value.values()]
      .filter((j) => j.state === 'Pending')
      .map((j) => j.id + (j.priority ?? ''))
      .join(),
  )
  let orderTimer = 0
  watch(
    waitingKey,
    (key) => {
      window.clearTimeout(orderTimer)
      if (!key) return
      orderTimer = window.setTimeout(async () => {
        order.value = (await fetchQueueOrder()) ?? order.value
      }, 300)
    },
    { immediate: true },
  )
  onUnmounted(() => window.clearTimeout(orderTimer))

  const lists = computed(() => {
    const processing: JobRecord[] = []
    const queued: JobRecord[] = []
    const failed: JobRecord[] = []
    const held: JobRecord[] = []
    const finished: JobRecord[] = []
    for (const job of jobs.value.values()) {
      if (job.state === 'Processing') processing.push(job)
      else if (job.state === 'Pending') queued.push(job)
      else if (job.state === 'Failed') failed.push(job)
      else if (job.phase === 'skipped' && job.error_category === 'held_after_cancel') held.push(job)
      else finished.push(job)
    }
    // By the order of the service. A file it did not list yet, by the same rules.
    const place = new Map(order.value.map((id, i) => [id, i]))
    queued.sort(
      (a, b) =>
        rank(a) - rank(b) ||
        (place.get(a.id) ?? Infinity) - (place.get(b.id) ?? Infinity) ||
        a.created_at.localeCompare(b.created_at),
    )
    held.sort((a, b) => (a.input_path || '').localeCompare(b.input_path || ''))
    finished.sort((a, b) => (b.finished_at || '').localeCompare(a.finished_at || ''))
    return { processing, queued, failed, held, finished }
  })

  return {
    processing: computed(() => lists.value.processing),
    queued: computed(() => lists.value.queued),
    failed: computed(() => lists.value.failed),
    held: computed(() => lists.value.held),
    finished: computed(() => lists.value.finished),
  }
}
