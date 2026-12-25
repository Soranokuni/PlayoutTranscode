# Proposal: replace the file of an asset (C-17)

Status: **the server is implemented** (`src/replace.rs`), as `V2-0-CONTRACT.md` §6l describes it. Where this text
differs, that one is right. Off (`[ingestion] replace_file`) until PlayOut has its change. The web UI is not built yet.

## The problem

Every ingest gets a new uuid (`processor.rs`, `process_file_inner`: `metadata_uuid = Uuid::new_v4()`).
`db::mark_ready_with_qc` can carry a trim and move sub-clips to a new file, but only when the same
uuid is published again, and its one caller always passes the new uuid. So that code never runs. A
corrected master arrives as a different asset: its trim, rating, warnings, folder and sub-clips
have to be entered again, and every playlist row still points at the old one.

## What the operator does

1. Drops the corrected file in the watch folder, as today. It is encoded and checked as a new asset.
2. On the **old** asset: right click, **Replace file...**, and picks the new asset (latest first).
3. Sees what will happen before confirming: both durations, whether the trim fits, and each
   sub-clip as "fits" or "no longer fits".
4. Confirms. The old asset keeps its uuid, name, folder, rating, content warnings, TP, trim and sub-clips,
   and now plays the new file. Playlists need no change.
5. The previous file waits in the recycle bin as "<name> (before replacement)". **Undo** swaps back.

The web UI dialogs are shown to the owner as a mockup, and approved, before they are built.

The encode and QC finish *before* anything is replaced, so the pipeline does not change.

## How it works

The two rows **swap files** in one transaction. With the file goes everything that describes it:
path, duration, fps, frames, GOP, keyframes, `mezzanine_ok`, QC report, QC codes and verdict,
loudness, fingerprint and source hash. Editorial fields stay where they are. No file is moved,
renamed or deleted. The row that receives the old file goes to the recycle bin.

- **An untrimmed asset stays untrimmed:** its OUT becomes the end of the new file, on both rows. A
  longer master is not cut at the old end. This is the rule of `carried_trim` in `db.rs`.
- **Sub-clips follow the old uuid,** also those in the recycle bin, so a restored one does not play
  the old master. The code in `mark_ready_with_qc` skips recycled ones today.
- **Undo needs its own record,** written in the same transaction: the partner uuid and the trims
  before the change. Without it a clamp or reset cannot be taken back.
- **Both sidecars are written from the data of the transaction,** right after the commit. A start-up
  pass repairs a sidecar whose uuid is not the one in the registry. `regenerate-sidecar` is not
  enough: it answers 404 for a recycled row and writes no QC report, loudness or hash.
- **The replaced source must not come back.** Dedupe ignores recycled rows, so if the old source is
  still in the watch folder it would be encoded again at the next start, under its old name. A
  source replaced this way counts as already handled.

```
POST /api/v2/assets/{uuid}/replace     {"with_uuid": "...", "dry_run": true, "if_trim_does_not_fit": "refuse"}
200  {"trim": {"fits": false, "in_ms": 5000, "out_ms": 50000, "new_duration_ms": 40000},
      "subclips": [{"uuid": "...", "display_name": "...", "fits": true}], "applied": false}
POST /api/v2/assets/{uuid}/replace/undo
```

`if_trim_does_not_fit`: `refuse` (default, 409 `trim_does_not_fit`), `clamp` or `reset`.
Refused with 409: either asset not `ready`, a sub-clip on either side, the new asset has sub-clips
of its own, or either is in the recycle bin.

Undo is a new check, not a replay. It is refused with 409 when either file is missing from the
disk, or when either asset changed after the replacement (file, trim, sub-clips, recycle bin). It
never overwrites a later edit.

SSE sends `assets_changed` for every uuid touched. No new
status and no changed field, so today's PlayOut keeps working while the service is up.

**PlayOut needs one change in the same release.** Its media cache is keyed by path and takes the
uuid of a sidecar only when it has none (`scanner.rs`). If it starts with the service down, a file
cached before the swap keeps the old uuid, and the offline library offers the old master. It must
take the uuid of the sidecar when the two differ.

## The hard cases

| Case | Behaviour |
|---|---|
| New file shorter than the trim | Never silent. The dialog opens on **Cancel**, and never preselects another choice. It also offers **clamp** (keep IN, OUT = end of the new file) or **reset** (whole file). Clamp is only offered when IN is inside the new file. Today's code would reset, which can put a leading slate on air. |
| A sub-clip no longer fits | Named in the dialog. After confirmation it becomes `error` with `subclip_outside_reencoded_parent` until it is cut again. The others keep playing. `PUT /trim` changes only the two trim columns today; it must also judge the sub-clip again, or it stays `error` for ever. |
| Old file is on air now | It plays to its end: its file is not touched, and PlayOut already refuses to change the path of the row on air (`rundown.ts`, `isOnAirRow`). The next time the row is played it uses the new file. The fetch button of the MediaInspector does not have this check and needs it. |
| It is the next row, already preloaded | PlayOut's preload fingerprint contains the path, so it loads again. **To be tested on the engine before T6 merges**; if it lands seconds before the cut, PlayOut should hold the change until after it. |
| New file fails QC | It is an `error` asset and cannot be picked. The old asset stays exactly as it was. |
| Purging the old file while it plays | "Empty recycle bin" and single purge act at once, and could remove it. They refuse a file replaced in the last 24 hours, unless the operator confirms by name. |
| Undo after a purge | Refused: the old file is gone. The dialog of the purge says so. |

## Work

Transcoder: route, swap transaction, undo, sidecars, tests for each row above (including a crash
between the commit and the sidecars), the `contract_boundary` test. Web UI: menu entry and dialog,
after the owner approves the mockup.
PlayOut: the preload test above; its library menu can call the same route later.

## Open points for T6

1. **Which assets can be replaced.** As written, both must be `ready`. An asset that is `error` or
   `missing` is a likely reason to want a replacement. Recommended: the old one may be `ready`,
   `error` or `missing`; the new one must be `ready`. Undo then returns to the broken file, and says so.
2. **A trim can fit and still be wrong,** when the new master has a longer or shorter leader.
   Recommended: the dialog shows the IN and OUT frame of both files side by side. Part of the mockup.
