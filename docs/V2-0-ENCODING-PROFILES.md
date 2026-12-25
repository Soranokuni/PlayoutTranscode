# V2-0 Encoding Profiles — Frozen V1 FFmpeg Generation and Output Behavior

> **Superseded for current behaviour by §0 below (slices 5 and 6).** §1–§8 are
> kept as the record of what V1 did. The wire contract is unchanged: every
> profile still reports `fps_num/fps_den = 25/1`, `duration_ms` still comes
> from ffprobe of the output, trim semantics and paths are untouched.

## 0. Current profiles (slices 5–6)

**Routing** (`ProbeData::profile_id`, `src/probe.rs`). The scan is decided by
an `idet` pass over up to 600 real frames (started 20% into files over 60 s),
overruling the container flag when the counts are clear and consistent: PsF
flagged `tt` is progressive, unflagged interlace is interlaced. The *motion
rate* is the field rate of interlaced material and the frame rate
(`avg_frame_rate` preferred) of progressive.

| Motion rate | Height | Profile | Output |
|---|---|---|---|
| >= 40/s (1080i50, 1080p50, 720p50, 576i50, 59.94i/p) | any | **B** | 1080i50 TFF |
| progressive, not within 0.5 of 25 (23.976, 24, 29.97, 30, VFR ~24) | any | **B** (pulldown) | 1080i50 TFF |
| 25p | >= 700 | **A** | 1080p25 |
| 25p | < 700 | **C** | 1080p25 |

**Picture paths** (`profiles::plan_video`):
- A / C: `[bwdif=mode=send_frame]` (only if the source is interlaced) → `fps=25/1` → scale → pad.
- B, 1080-line interlaced at 25 frames with no vertical resize: `fps=25/1` → `setfield` (+ `fieldorder=tff` for BFF) → `scale=...:interl=1` → pad. Fields are never deinterlaced.
- B, progressive film / 30p (`VideoPath::FieldCadence`): scale → pad (4:2:2) at the source rate → `fps=50/1` (each frame held for 2 or 3 fields; 1 or 2 for 30p) → `interlace=scan=tff:lowpass=off` → field-aware 4:2:0. Measured on 1080p23.976: one repeated field twice a second instead of one repeated frame once a second, 1.33x the 25p encode time, +3% size.
- B, everything else: `[bwdif=mode=send_field]` → `fps=50/1` → progressive scale to 4:2:2 → pad → `interlace=scan=tff:lowpass=complex` → field-aware 4:2:0 (`scale=interl=1`). 59.94 material is decimated to 50.
- Every chain ends with `setparams` tagging BT.709 limited on the frames themselves.

**Geometry**: DAR = width × SAR / height (container DAR if SAR is absent), snapped to 4:3 / 16:9 within 3%, fitted into 1920x1080 with `flags=lanczos+accurate_rnd+full_chroma_int`, centred even pad, `setsar=1`. 720x576 4:3 → 1440x1080; anamorphic 16:9 SD and HDV 1440x1080 → 1920x1080. 720x608 (D10/IMX) is cropped to 576 active lines keeping its DAR; 1088-line sources to 1080 keeping their SAR.

**Colour**: scale `in_color_matrix` from the source tag (`bt709`; `smpte170m`/`bt470bg` → 601; `bt2020*`), untagged SD = 601, untagged HD = 709; `in_range` from the tag (or `yuvj*`), else limited; out BT.709 limited. All three profiles tag `bt709` primaries/transfer/matrix (C used to tag `smpte170m`). HDR (`smpte2084`, `arib-std-b67`) is tone-mapped with `zscale` + `tonemap=hable:desat=0` when the build has them; otherwise it is matrix-converted only.

**Encoder** (defaults, measured in slice 6a): libx264 High@4.2 yuv420p, `preset=medium`, `tune=film`, CRF 22 / 21 / 18, maxrate/bufsize 20M/30M, 20M/30M, 8M/12M, `keyint=min-keyint=50`, `open-gop=0`, `scenecut=0`; B adds `interlaced=1:tff=1:pic-struct=1`, `-flags +ilme+ildct -field_order tt`. Input `-fflags +genpts+discardcorrupt`; `-filter_threads` = the per-encode thread share. `-video_track_timescale` is a multiple of the frame-rate numerator (1000 for 25/1).

**Audio**: two or more mono source tracks are joined (tracks 1+2 → L/R) unless `dual_mono`; known multichannel layouts get a BS.775 matrix downmix, unknown/discrete ones take channels 1/2; no channel count fails. Every path starts with `aresample=[resampler=soxr:]osr=48000:async=1:min_hard_comp=0.1:first_pts=0` (soxr only when the build has libsoxr; `-async 1` is gone). Default policy EBU R128 (-23 LUFS / -1 dBTP) two-pass; linear whenever the projected true peak allows. `passthrough_validate` / `analyze_only` measure but never apply loudnorm.

**Additional QC findings** (`processor::run_qc_evaluation`), blocking unless noted:

| code | condition |
|---|---|
| `closed_gop_violation` | any keyframe interval longer than one GOP + ½ frame (previously only shorter ones failed); the last interval may be short |
| `output_geometry_mismatch` | output is not 1920x1080 |
| `output_pix_fmt_mismatch` | output is not yuv420p |
| `output_color_tags_mismatch` | output not tagged bt709/bt709/bt709, range tv |
| `output_field_order_mismatch` | B output not `tt`, A/C output not `progressive` |
| `output_audio_channels_mismatch` | channel count differs from the policy's |
| `output_loudness_off_target` | normalising policy, re-measured output > ±1 LU from target |
| `output_true_peak_exceeded` | re-measured true peak > target + 0.5 dB |
| `output_loudness_unverified` | warning: the re-measure did not run |
| `hdr_not_tonemapped` | warning: HDR source, no zscale/tonemap in this ffmpeg |
| `hdr_tonemapped_to_sdr` | info |
| `subtitles_dropped` | warning: subtitle streams of the source, or captions in its SMPTE 436M data, that are not in the output; `measured` has kind and language |
| `subtitles_saved` | info: text subtitles of the source (SRT, ASS, MP4 text) are kept as UTF-8 in `<target>/sidecars/<name of the media file>.<language>.srt`, a second one of a language as `.<language>.2.srt`, on the clock of the output. They stay with the media file when it is replaced and are deleted with it. Drawings of an ASS come out as their code. What cannot be read whole is not saved, and is in `subtitles_dropped` |
| `captions_broken` | warning: CEA-608/708 inside the picture is missing from the output or no longer whole (every source that is not 25 frames a second) |
| `captions_kept` | info: CEA-608/708 inside the picture is in the output, frame for frame |
| `captions_unchecked` | warning: the captions of the source or of the output could not be read (`measured` says which kind), so nobody knows whether some were lost |
| `ancillary_dropped` | info: SMPTE 436M data was not carried over; no captions in the first 20 s nor in 20 s from the middle |
| `encoded_on_card`, `not_encoded_on_card` | info, only with `hardware_encoder`: `measured` has the card, or why libx264 did it |
| `video_copied`, `video_not_copied` | info, only with `copy_conforming_video`: the picture was kept, or `measured` says why it was encoded |

**Keeping the picture** (`[encoding] copy_conforming_video`, off by default, only in `config.toml`: `PUT /api/config` passes over it; `src/conform.rs`): `-c:v copy` for a file that is already what this encoder makes. The sound always goes through the chain above, so its level, channels and length are those of a normal encode. All of these have to hold, and anything else, a failed step included, means a normal encode:

- H.264 Main or High, level up to 4.2, 8-bit 4:2:0, 1920x1080, SAR 1:1, BT.709 limited. Both ffprobe and the SPS have to say so, and there is one SPS in the whole file. No rotation, crop or HDR side data.
- 25/1 progressive, or 1080i50 TFF as MBAFF. The flag, the SPS and `idet` agree. Fields coded as pictures (PAFF) are encoded.
- Every frame exactly 40 ms after the one before, the first at the start of the file and not after the sound.
- An IDR picture every 50 frames and nowhere else, counted in the NAL units. ffprobe marks the keyframes of an open GOP like those of a closed one. No other frame is marked as a keyframe: a seek would go there.
- Average rate up to the profile's `maxrate`, and no GOP above `maxrate` x 2 s + `bufsize`.
- Afterwards the source and the copy are decoded whole: the same frames, at the same times, all flagged with the same scan, without a complaint of the decoder. A copy that then fails QC is encoded as well before there is a verdict.

**Encoding on a graphics card** (`[encoding] hardware_encoder`, off by default, only in `config.toml`; `src/card.rs`): `nvenc`, `qsv` or `amf` for profiles A and C. 1080i stays with libx264.

- **The test comes first.** `POST /api/v2/hardware-test` encodes 8 s from the middle of up to three finished 25p films on the card and with libx264, for each profile. It passes when VMAF is at most 1 below libx264 on average and 3 below in the worst hundredth of the frames, and when the file is built like ours (every point of the list above). The verdict holds for this computer, its card and driver, this FFmpeg and these settings; when one changes, a new test is needed. It is kept in `<data>/hardware-test.json`. `GET` on the same address says what is used and why not.
- **Never beside CasparCG.** The card is used only while Aether reports that it is off air (`host-hint`). When it goes on air, the encode on the card is killed within a fraction of a second and libx264 starts from the beginning, with the limits of `host-hint`. Silence counts as on air. `hardware_without_aether = true` is for a computer without CasparCG: it holds only where no Aether ever reported and while no `casparcg.exe` runs, which is looked at every second.
- **Each file is checked.** After the encode the structure is checked again, then the usual QC runs, and captions that libx264 would have kept have to be there. When the card fails, or the file is not right, libx264 makes it; that costs no attempt.

Baseline: commit `f1b86cc5428b02b3cb24762598b0a4909e5d599d` (`main`).
Reference code: `src/profiles.rs`, `src/encoder.rs`, `src/processor.rs`, `src/probe.rs`, `src/config.rs`.

This document freezes how V1 builds FFmpeg command lines and how it validates output. V2-0 does **not** change any of it.

## 1. Profile matrix (compile-time constants, `src/profiles.rs:39-76`)

| | Profile A | Profile B | Profile C |
|---|---|---|---|
| Target | 1920x1080 | 1920x1080 | 1920x1080 |
| Interlaced | no | yes (TFF) | no |
| colorspace / color_trc / color_primaries | bt709 | bt709 | smpte170m |
| h264 profile / level | high / 4.2 | high / 4.2 | high / 4.2 |
| pixel format | yuv420p | yuv420p | yuv420p |
| Default CRF / maxrate / bufsize | 24 / 15M / 16M | 23 / 15M / 16M | 20 / 5M / 6M |
| Extras | — | `-top 1 -field_order tt`, `x264 interlaced=1:pic-struct=1` | — |

Profile selection is made from the **source probe**: `height > 900` and interlaced field order (`tt|tb|tff|bff|bb|bt`) → B; `height > 900` progressive → A; else C (`src/probe.rs:39-48`). A disabled profile fails the job (`src/processor.rs:138-146`).

## 2. Observed V1 FPS behavior — MUST NOT be changed in V2-0

> V1 currently forces all encoded output to 25/1 CFR.
> This is observed behavior, not yet the final V2 contract.
> V2 must decide in a later profile/versioning PR whether to preserve source rational FPS or continue explicit target-profile normalization.

Evidence:
- `TARGET_FPS_NUM = 25`, `TARGET_FPS_DEN = 1` (`src/profiles.rs:4-5`) are used unconditionally; the source rationals passed into `build_ffmpeg_args` are ignored (`_source_fps_num`/`_source_fps_den`, `src/profiles.rs:100-101,105-106`).
- The `-vf` chain starts with `fps=25/1` and `-r 25/1` is passed to the encoder (`src/profiles.rs:123-124,141`), with `-fps_mode cfr` (`src/profiles.rs:127`).
- Output validation compares output fps against 25.0 (`src/processor.rs:267-272`); a source converted from another rate emits the informational warning `fps_converted` (`src/processor.rs:274-277`).
- `snap_fps_rational` still snaps source rationals to broadcast values (25/1, 30000/1001, 24000/1001, …, `src/probe.rs:286-301`), but the encoder then normalizes everything to 25/1.

## 3. Exact FFmpeg argument sequence (Profile A, default config, `src/profiles.rs:95-231` + `src/encoder.rs:100-103`)

Position-ordered (values in parentheses are defaults; `{}` = runtime value):

```text
-y
-hide_banner
-loglevel info
-stats
-analyzeduration (500M)
-probesize       (500M)
-fflags +genpts
-i <input_path>
-map_metadata -1
-map_chapters -1
-vf fps=25/1,scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p
-fps_mode cfr
-video_track_timescale 1000
-f mp4
-c:v libx264
-preset (medium)
-crf (24/23/20 per profile)
-maxrate (15M/15M/5M)
-bufsize (16M/16M/6M)
-profile:v high
-level 4.2
-pix_fmt yuv420p
-r 25/1
-colorspace <profile>
-color_trc <profile>
-color_primaries <profile>
-g 50
-keyint_min 50
-sc_threshold 0
-x264-params open-gop=0:keyint=50:min-keyint=50:scenecut=0          (Profile B appends :interlaced=1:pic-struct=1)
-top 1 -field_order tt                                               (Profile B only)
-tune (film, omitted when "none")
-movflags +faststart
-threads <effective_threads_per_encode>
-map 0:v:0
-map 0:a:0?
-c:a <audio_codec>
<audio branch args — see §4>
-max_muxing_queue_size 4096
-metadata playoutvue_id=<uuid>           ← inserted here by encoder (src/encoder.rs:100-103)
<output_path>
```

Properties inherited from these args:
- GOP = 2 seconds: `compute_gop_size(fps) = round(fps × 2)`, 50 frames at 25 fps (`src/profiles.rs:244-248`); enforced by `-g`, `-keyint_min`, `open-gop=0`, `scenecut=0`.
- Container: MP4, faststart (`+faststart`). `-map_metadata -1` strips source metadata except the injected `playoutvue_id` tag.
- Audio mapping is optional (`0:a:0?`): sources without audio still encode.
- `-threads` is always explicit: `ffmpeg_threads` override, else `cpu_cores / max_concurrency` (min 1) (`src/config.rs:74-94`).
  An encode that starts while no other job runs or waits, with Aether there and reporting off air, gets
  `cpu_cores` threads, or every logical core up to 16 when that is 0. Never with `ffmpeg_threads` set, nor on a
  system that refuses the CPU share, since nothing could hold it back when Aether goes on air. Measured on 40 s
  of 1080p25, 1080i50 and 576p25 with 12 threads instead of 3: 2.2 to 2.3 times as fast, SSIM equal or up by
  0.0001, VMAF within 0.02, 1 to 2% more bytes. While Aether is on air: see `air_guard` in the contract.
- `-video_track_timescale` = `fps_den × 1000` = 1000.

## 4. Audio branch (`src/profiles.rs:202-225`)

Always resampled/downmixed to **48 kHz stereo (2 channels)**:

| audio_codec | extra args | notes |
|---|---|---|
| `aac` (default) | `-b:a` (320k default), `-ar 48000`, `-ac 2`, `-async 1` | `-async 1` only on this branch |
| `pcm_s16le` | `-ar 48000`, `-ac 2` | no bitrate arg |
| `libmp3lame` | `-b:a` (320k), `-ar 48000`, `-ac 2` | |

No loudness processing, no channel-layout preservation, no passthrough, no mono/dual-mono policy exists in V1. **Two-pass loudnorm is NOT implemented** (no `loudnorm`/`ebur128` reference exists in any source file; see the V2-8 roadmap slice).

## 5. Progress and diagnostics (`src/encoder.rs`)

- Parsed from `-stats` stderr lines via regexes: `time=`, `frame=`, `fps=`, `bitrate=`, `speed=` (`src/encoder.rs:12-16,182-236`); progress events throttled to ≥ 250 ms in `src/processor.rs:159-191`.
- stderr ring buffer capped at 200 lines (`src/encoder.rs:160`); on failure the last 50 lines are surfaced as `stderr_log` on the job (`src/encoder.rs:284`) and a one-line summary via `summarize_stderr` (`src/encoder.rs:50-78`).
- The ffmpeg PID is registered in `active_pids` for service-stop kill (`src/encoder.rs:130-135`).

## 6. Post-encode validation sequence (`src/processor.rs:198-307`)

1. Output file exists and size > 0 (`:219-227`).
2. Advisory exclusive-lock probe (`try_acquire_output_lock`, `:232-240,472-501`) — failure is **advisory only**; validation continues.
3. `probe_with_retry`: ffprobe of the output, 3 attempts × 500 ms (`:506-531`).
4. `classify_probe_match`: video stream present; audio absence is warn-only; output duration within 2 frames of the source duration (min tolerance 40 ms) (`:535-559`).
5. Contract checks (`:259-307`), each appending to `warnings` and clearing `mezzanine_ok` on failure:

| warning code | condition | blocks ready? |
|---|---|---|
| `fps_mismatch: got X expected 25` | output fps deviates > 0.01 from 25.0 | no — warning only; `mezzanine_ok=false`, **status still `ready`** |
| `fps_converted: source X -> output Y` | source fps ≠ 25 | informational only |
| `zero_duration` | output duration ≤ 0 ms | no — warning only |
| `audio_sample_rate_not_48k: got N Hz` | output audio sample rate ≠ 48000 | no — warning only |
| `closed_gop_violation` | keyframe spacing not uniform at ≤ 2 s interval (tolerance half frame; fewer than 2 keyframes passes) | no — warning only |
| `missing_faststart` | "moov" atom not found in first 64 KiB | no — warning only |
| `trim_in_not_keyframe_aligned` (subclip API, `db::subclip_keyframe_warnings`; re-judged by the keyframe backfill, W-5) | subclip trim_in not within half a frame of a parent keyframe | no — advisory; the sub-clip inherits the parent's `mezzanine_ok` |

**Observed publication semantics:** in the current code these checks only produce warnings. `db::mark_ready` is called regardless with the `mezzanine_ok` flag, so an asset can be published with `status="ready"` and `mezzanine_ok=false`. Hard failures that route to `status="error"` + output deletion are: probe failure, encode failure, missing/zero-byte output, and duration mismatch beyond tolerance (`src/processor.rs:358-371`). V2 (AGENTS.md "Bold Rule") intends stricter ready semantics; that is a future, deliberate change — not V2-0.

6. `mezzanine_ok` additionally requires: `fps` field (float), `fps_num/fps_den` rationals from the output probe, `total_frames`, `gop_frames` (= round(fps×2)), `keyframe_safe_start_ms` (first keyframe, `src/probe.rs:303-332`), `keyframe_offsets` ms list (`src/processor.rs:596-637`).

## 7. Sidecar and DB publication order (`src/processor.rs:309-354`)

encode → flush-wait (`wait_for_file_flush`, `:561-594`) → validate → **write sidecar** → **`mark_ready`** → emit `completed` event. There is no `.tmp`-then-rename stage; ffmpeg writes directly to the final `videos/<stem>_<uuid>.mp4` name with `-y` (observable V1 behavior; atomic publication is the V2-6 slice).

## 8. Frozen configuration inputs

Fields of `[encoding]` / `[profiles]` that directly shape commands: `preset`, `tune`, `probesize`, `analyzeduration`, `audio_codec`, `audio_bitrate`, `ffmpeg_threads`, `cpu_cores`, per-profile `enabled/crf/maxrate/bufsize` (`src/config.rs:36-130`). Unknown/missing fields fall back to serde defaults on load; there is no config version key in V1 (V2-1 adds versioning — not V2-0).