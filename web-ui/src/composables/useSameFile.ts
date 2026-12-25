import { computed } from 'vue'
import { useStream, type JobRecord } from './useEventStream'

/** What became of a file that failed: it can be skipped as a copy later, and it
 *  can be ready later, from another job. */
export function useSameFile() {
  const { jobs, assets } = useStream()
  const byUuid = computed(() => new Map(assets.value.map((a) => [a.uuid, a])))
  const statusOf = (job: JobRecord) => (job.uuid ? byUuid.value.get(job.uuid)?.status : undefined)

  /** The fingerprint alone does not say that it is the same file: it reads only
   *  three pieces, and two cuts of one master can agree in them. At the same
   *  place in the watch folder as well, it is the file or a newer one of it. */
  const placeOf = (job: JobRecord) => (job.fingerprint === undefined ? undefined : `${job.fingerprint} ${job.input_path}`)

  /** The last clip that is ready from there. */
  const ready = computed(() => {
    const out = new Map<string, { uuid: string; at: string }>()
    for (const j of jobs.value.values()) {
      const place = placeOf(j)
      if (!place || !j.finished_at || j.state !== 'Completed' || statusOf(j) !== 'ready') continue
      if ((out.get(place)?.at ?? '') < j.finished_at) out.set(place, { uuid: j.uuid!, at: j.finished_at })
    }
    return out
  })
  const after = (job: JobRecord) => {
    const found = ready.value.get(placeOf(job) ?? '')
    return found && job.finished_at && found.at > job.finished_at ? found.uuid : undefined
  }
  /** A clip that failed, and the newer one that is ready. */
  const newer = computed(() => {
    const out = new Map<string, string>()
    for (const j of jobs.value.values()) {
      const found = j.uuid && statusOf(j) !== 'ready' ? after(j) : undefined
      if (found) out.set(j.uuid!, found)
    }
    return out
  })
  const newerThan = (uuid: string | undefined) => newer.value.get(uuid ?? '')
  /** A skipped copy has the clip of the one that failed, and the service compared
   *  all of the two. */
  const readyOf = (job: JobRecord) => after(job) ?? newerThan(job.uuid)

  /** Done for the queue, and still nothing that can play: made but not good, or
   *  a copy of a file that had failed and was not looked at again. */
  const noGood = (job: JobRecord) =>
    job.state === 'Completed' && (statusOf(job) === 'error' || (job.phase === 'skipped' && ALREADY_FAILED.test(job.error ?? '')))

  return { byUuid, readyOf, newerThan, noGood }
}

/** `processor.rs::ALREADY_FAILED`. A file that is there already says
 *  "an identical asset" instead. The clip that failed can be gone by now. */
const ALREADY_FAILED = /^Skipped: this media already failed QC(?: on (\w+))?/

/** Why the first one failed, as the skipped copy tells it. */
export const failedOn = (job: JobRecord): string | undefined => ALREADY_FAILED.exec(job.error ?? '')?.[1]
