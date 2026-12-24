# Proposal: replace the file of an asset (C-17)

Status: **proposal, nothing implemented.** Planned for package T6, after the owner's decision.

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
4. Confirms. The old asset keeps its uuid, name, folder, rating, warnings, TP, trim and sub-clips,
   and now plays the new file. Playlists need no change.
5. The previous file waits in the recycle bin as "<name> (before replacement)". **Undo** swaps back.

The encode and QC finish *before* anything is replaced, so the pipeline does not change.

## How it works

The two rows **swap files** in one transaction: path, duration, fps, frames, keyframes, QC report,
loudness, fingerprint and source hash. Editorial fields stay where they are. Sub-clips follow the
old uuid, with the logic already in `mark_ready_with_qc`. The row that receives the old file goes to
the recycle bin, so its retention rules apply. No file is moved, renamed or deleted. The two
sidecars are rewritten after the commit; if that fails the registry is still right and
`regenerate-sidecar` repairs them.

```
POST /api/v2/assets/{uuid}/replace     {"with_uuid": "...", "dry_run": true, "if_trim_does_not_fit": "refuse"}
200  {"trim": {"fits": false, "in_ms": 5000, "out_ms": 50000, "new_duration_ms": 40000},
      "subclips": [{"uuid": "...", "display_name": "...", "fits": true}], "applied": false}
POST /api/v2/assets/{uuid}/replace/undo
```

`if_trim_does_not_fit`: `refuse` (default, 409 `trim_does_not_fit`), `clamp` or `reset`.
Refused with 409: either asset not `ready`, a sub-clip on either side, the new asset has sub-clips
of its own, or either is in the recycle bin. SSE sends `assets_changed` for every uuid touched. No new
status and no changed field, so today's PlayOut keeps working.

## The hard cases

| Case | Behaviour |
|---|---|
| New file shorter than the trim | Never silent. The dialog offers **clamp** (keep IN, OUT = end of the new file) or **reset** (whole file). Clamp is only offered when IN is inside the new file. Today's code would reset, which can put a leading slate on air. |
| A sub-clip no longer fits | Named in the dialog. After confirmation it becomes `error` with `subclip_outside_reencoded_parent` until it is cut again. The others keep playing. |
| Old file is on air now | It plays to its end: its file is not touched, and PlayOut already refuses to change the path of the row on air (`rundown.ts`, `isOnAirRow`). The next TAKE uses the new file. |
| It is the next row, already preloaded | PlayOut's preload fingerprint contains the path, so it loads again. **To be tested on the engine before T6 merges**; if it lands seconds before the cut, PlayOut should hold the change until after it. |
| New file fails QC | It is an `error` asset and cannot be picked. The old asset stays exactly as it was. |
| Purging the old file while it plays | Same as any recycled asset today. Automatic purge must skip rows recycled in the last 24 hours. |

## Work, if approved

Transcoder: route, swap transaction, undo, sidecars, tests for each row above (including a crash
between the commit and the sidecars), the `contract_boundary` test. Web UI: menu entry and dialog.
PlayOut: the preload test above; its library menu can call the same route later.
