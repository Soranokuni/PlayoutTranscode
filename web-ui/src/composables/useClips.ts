/** What can be done with one clip. Each answers whether it was done, and says why not. */
import { call, type Answer } from '../api/call'
import { t, type Key } from '../i18n'
import { clipName } from '../lib/clips'
import { toast } from '../lib/toast'
import { useStream, type AssetRecord } from './useEventStream'

export function useClips() {
  const { refreshAsset } = useStream()
  const at = (a: AssetRecord, what: string) => `/api/assets/${encodeURIComponent(a.uuid)}/${what}`

  function said(r: Answer<object>, good?: Key, detail?: string): boolean {
    if (!r.ok) toast('error', t('common.failed'), r.error)
    else if (good) toast('success', t(good), detail)
    return r.ok
  }

  async function rename(a: AssetRecord, name: string) {
    const r = await call(at(a, 'rename'), { method: 'PUT', body: { display_name: name } })
    if (r.ok) await refreshAsset(a.uuid)
    return said(r, 'clip.renamed', name)
  }

  async function saveTrim(a: AssetRecord, from: number, to: number) {
    const r = await call(at(a, 'trim'), { method: 'PUT', body: { trim_in_ms: from, trim_out_ms: to } })
    if (r.ok) await refreshAsset(a.uuid)
    return said(r, 'clip.trimSaved', clipName(a))
  }

  async function makeSubclip(a: AssetRecord, name: string, from: number, to: number) {
    const r = await call<{ uuid: string }>(at(a, 'subclip'), {
      method: 'POST',
      body: { display_name: name, trim_in_ms: from, trim_out_ms: to },
    })
    if (r.ok && r.data.uuid) await refreshAsset(r.data.uuid)
    return said(r, 'clip.subMade', name) ? (r.data.uuid ?? '') : null
  }

  async function restore(a: AssetRecord) {
    const r = await call(at(a, 'restore'), { method: 'POST' })
    if (r.ok) await refreshAsset(a.uuid)
    return said(r, 'clip.restored', clipName(a))
  }

  async function makePreviews(a: AssetRecord) {
    const r = await call(`/api/v2/assets/${encodeURIComponent(a.uuid)}/previews`, { method: 'POST' })
    if (r.error === 'previews_off') return void toast('warning', t('clip.previewsOff'))
    if (r.error === 'not_running') return void toast('warning', t('clip.previewsStopped'))
    said(r, 'clip.previewsAsked')
  }

  return { rename, saveTrim, makeSubclip, restore, makePreviews }
}
