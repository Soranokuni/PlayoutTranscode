/** What needs somebody: what failed, why, and the button that helps. */
import { computed } from 'vue'
import { isKey, t, type Key } from '../i18n'
import { copyText } from '../lib/clipboard'
import { describeErrorCategory } from '../lib/errorCategories'
import { faultOf, sayFinding } from '../lib/findings'
import { fileName } from '../lib/format'
import { go } from '../lib/route'
import { hasSeen, markSeen } from '../lib/seen'
import { toast } from '../lib/toast'
import { useActions } from './useActions'
import { useJobLists } from './useJobLists'
import { useStream, type AssetRecord, type JobRecord } from './useEventStream'
import { failedOn, useSameFile } from './useSameFile'

export interface Fix {
  label: string
  run: () => unknown
}
export interface Trouble {
  id: string
  tone: 'bad' | 'warn'
  what: string
  /** The file or the folder. Never translated. */
  name: string
  path?: string
  why: string
  /** As the service wrote it, where no sentence of ours covers it. */
  raw?: string
  thumb?: string | null
  /** The first one is the one that helps. */
  fixes: Fix[]
}

/** Which way out helps with which fault. Any other: try again. */
const WAY: Record<string, 'copy' | 'folders' | 'quality' | 'space' | 'tools'> = {
  source_missing_on_recovery: 'copy',
  probe_failure: 'copy',
  path_outside_watch_folder: 'folders',
  profile_disabled: 'quality',
  io_disk_full: 'space',
  // From the check of the finished file.
  zero_duration: 'copy',
  duration_delta_exceeded: 'copy',
  output_duration_mismatch: 'copy',
  no_video_stream: 'copy',
  source_unreadable: 'copy',
  source_probe_failed: 'copy',
  unsupported_codec: 'copy',
  unsupported_audio_channel_layout: 'copy',
  output_loudness_off_target: 'quality',
  output_true_peak_exceeded: 'quality',
  hdr_not_tonemapped: 'tools',
}
/** It plays, but somebody should know. The rest of the warnings only inform. */
const WORTH_A_LOOK = ['silent_audio_loudness_skipped', 'hdr_not_tonemapped', 'output_loudness_unverified']

export function useTroubles() {
  const { assets, watchfolder } = useStream()
  const { retry, dismiss } = useActions()
  const { failed, held, finished } = useJobLists()

  async function copy(path: string) {
    const ok = await copyText(path)
    toast(ok ? 'success' : 'error', t(ok ? 'fix.copied' : 'fix.notCopied'), path)
  }

  function way(code: string, path: string): Fix | null {
    const to = (label: Key, run: () => unknown): Fix => ({ label: t(label), run })
    switch (WAY[code]) {
      case 'copy':
        return to('fix.copy', () => copy(path))
      case 'folders':
        return to('fix.folders', () => go('settings', 'folders'))
      case 'quality':
        return to(code === 'profile_disabled' ? 'fix.profile' : 'fix.loudness', () => go('settings', 'quality'))
      case 'space':
        return to('fix.space', () => go('library', 'bin'))
      case 'tools':
        return to('fix.tools', () => go('settings', 'service'))
    }
    return null
  }

  const { byUuid, readyOf, noGood: isNoGood } = useSameFile()
  const noGood = computed(() => finished.value.filter(isNoGood))

  function ofFailed(job: JobRecord): Trouble {
    const asset = job.uuid ? byUuid.value.get(job.uuid) : undefined
    const own = job.error_category && !['validation_failure', 'transcode_failure'].includes(job.error_category)
    const code = failedOn(job)
    const fault = own ? null : (faultOf(asset) ?? (code && isKey(`qc.${code}`) ? { code } : null))
    const said = fault ? sayFinding(fault) : null
    const about = describeErrorCategory(job.error_category)
    const helps = way(fault?.code ?? '', job.input_path) ?? way(job.error_category ?? '', job.input_path)
    // One that was made and is no good has no retry in the queue.
    const again: Fix = job.phase === 'completed'
      ? { label: t('fix.lookOne'), run: () => go('library', 'error') }
      : { label: t('queue.retry'), run: () => retry(job.id) }
    const same = noGood.value.filter((j) => j.id !== job.id && !!j.uuid && j.uuid === job.uuid)
    return {
      id: job.id,
      tone: 'bad',
      what: said?.what ?? (job.phase === 'skipped' ? t('queue.historyFailed') : about.label),
      name: fileName(job.input_path),
      path: job.input_path,
      why: [said?.why || about.hint, about.quarantined ? t('queue.quarantine') : ''].filter(Boolean).join(' '),
      raw: said?.why || about.hint ? undefined : job.error?.split('\n')[0],
      thumb: asset?.analysis?.thumb,
      fixes: [...(helps ? [helps, again] : [again]), { label: t('fix.ignore'), run: () => [job, ...same].forEach((j) => void dismiss(j.id)) }],
    }
  }

  function ofHeld(job: JobRecord): Trouble {
    const about = describeErrorCategory('held_after_cancel')
    return {
      id: job.id,
      tone: 'warn',
      what: about.label,
      name: fileName(job.input_path),
      path: job.input_path,
      why: about.hint,
      fixes: [
        { label: t('queue.ingest'), run: () => retry(job.id) },
        { label: t('queue.leave'), run: () => dismiss(job.id) },
      ],
    }
  }

  function ofWarning(a: AssetRecord, code: string): Trouble {
    const said = sayFinding(a.qc_report?.findings?.find((f) => f.code === code) ?? { code })
    const helps = way(code, a.current_path)
    return {
      id: `seen-${a.uuid}`,
      tone: 'warn',
      what: said.what,
      name: a.display_name || fileName(a.current_path),
      path: a.current_path,
      why: said.why,
      thumb: a.analysis?.thumb,
      fixes: [...(helps ? [helps] : []), { label: t('fix.seen'), run: () => markSeen(a.uuid) }],
    }
  }

  return computed<Trouble[]>(() => {
    const out: Trouble[] = (watchfolder.value?.missing_folders ?? []).map((path) => ({
      id: `folder-${path}`,
      tone: 'bad',
      what: t('folders.unreachable'),
      name: path,
      why: t('trouble.folder.hint'),
      fixes: [{ label: t('fix.folders'), run: () => go('settings', 'folders') }],
    }))
    // One card for a clip and its copies, and none once the file is ready.
    const told = new Set(failed.value.map((j) => j.uuid))
    const copies = noGood.value.filter((j) => !told.has(j.uuid) && told.add(j.uuid))
    const open = [...failed.value, ...copies].filter((j) => !readyOf(j)).sort((a, b) => (b.finished_at || '').localeCompare(a.finished_at || ''))
    out.push(...open.map(ofFailed))

    const gone = assets.value.filter((a) => a.status === 'missing')
    if (gone[0]) {
      out.push({
        id: 'missing',
        tone: 'bad',
        what: t('trouble.missing', { n: gone.length }),
        name: gone.slice(0, 3).map((a) => a.display_name || fileName(a.current_path)).join(', '),
        why: t('trouble.missing.hint'),
        fixes: [{ label: t('fix.look'), run: () => go('library', 'missing') }],
      })
    }

    out.push(...held.value.map(ofHeld))
    for (const job of finished.value) {
      const a = job.state === 'Completed' && job.phase !== 'skipped' && job.uuid ? byUuid.value.get(job.uuid) : undefined
      if (!a || a.status !== 'ready' || hasSeen(a.uuid)) continue
      const code = a.warnings?.find((w) => WORTH_A_LOOK.includes(w))
      if (code) out.push(ofWarning(a, code))
    }
    return out
  })
}
