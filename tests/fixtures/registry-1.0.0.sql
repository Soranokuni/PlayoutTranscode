-- A registry exactly as the station's 1.0.0 (tag baseline-2026-12) leaves it: a film with a trim,
-- an age rating and TP, a sub-clip of it, an interlaced clip with a trim, an SD clip that was renamed
-- and moved, a 23.976 clip, and a file that could not be read. Made by running that very program;
-- only the folder was renamed. Do not edit by hand: it is what an upgrade finds.
BEGIN TRANSACTION;
CREATE TABLE cancelled_sources (
            path         TEXT PRIMARY KEY NOT NULL,
            size_bytes   INTEGER NOT NULL,
            mtime_secs   INTEGER NOT NULL,
            cancelled_at TEXT NOT NULL,
            asked_at     TEXT
        );
CREATE TABLE media_assets (
            uuid         TEXT PRIMARY KEY,
            fingerprint  INTEGER NOT NULL,
            source_sha256 TEXT DEFAULT NULL,
            current_path TEXT NOT NULL,
            duration_ms  INTEGER NOT NULL DEFAULT 0,
            trim_in_ms   INTEGER NOT NULL DEFAULT 0,
            trim_out_ms  INTEGER NOT NULL DEFAULT 0,
            rating       TEXT NOT NULL DEFAULT 'NONE',
            tp           TEXT NOT NULL DEFAULT 'None',
            status       TEXT NOT NULL DEFAULT 'processing',
            display_name TEXT NOT NULL DEFAULT '',
            virtual_folder TEXT NOT NULL DEFAULT '/',
            mezzanine_ok BOOLEAN NOT NULL DEFAULT 0,
            fps REAL NOT NULL DEFAULT 0.0,
            fps_num INTEGER NOT NULL DEFAULT 0,
            fps_den INTEGER NOT NULL DEFAULT 0,
            total_frames INTEGER NOT NULL DEFAULT 0,
            gop_frames INTEGER NOT NULL DEFAULT 0,
            keyframe_safe_start_ms INTEGER NOT NULL DEFAULT 0,
            warnings TEXT NOT NULL DEFAULT '[]',
            keyframe_offsets_json TEXT NOT NULL DEFAULT '[]',
            deleted_at TEXT DEFAULT NULL,
            original_virtual_folder TEXT DEFAULT NULL,
            parent_uuid TEXT DEFAULT NULL,
            qc_verdict_key TEXT DEFAULT NULL
        , qc_report_json TEXT DEFAULT NULL, loudness_json TEXT DEFAULT NULL);
INSERT INTO "media_assets" VALUES('0c5f688b-77db-4b49-b28b-a48971de3b66',4168286252756164529,'37c6d95a4e02c58327275d8df9a3ad5ea9aace937221fd9de71ea69bd08cf020','D:/Media/ingest\Broken.mp4',0,0,0,'NONE','None','error','Broken','/',0,0.0,0,0,0,0,0,'["source_probe_failed"]','[]',NULL,NULL,NULL,'96c5ce3f0be27c9dd70fd5a1031b3dd0c26fd6ed674f99c40a698250fedf8a38',NULL,NULL);
INSERT INTO "media_assets" VALUES('cdc3bdf5-e481-4293-a41a-6510d35b8626',-4498420819149329543,'4cb30e6a8fbc4803674f55522f72ea69786b5d81994ad9bb534ee15683c5a068','D:/Media/library\videos\film_23976_cdc3bdf5-e481-4293-a41a-6510d35b8626.mp4',10000,0,10000,'NONE','None','ready','Film 23976','/',1,25.0,25,1,250,50,0,'["fps_converted"]','[0,2000,4000,6000,8000]',NULL,NULL,NULL,NULL,'{"passed":true,"blocking_errors":0,"warnings_count":1,"findings":[{"severity":"warning","code":"fps_converted","message":"Input frame rate was converted to match output profile standard","measured":"23.976 fps","expected":"25.000 fps"}]}','{"integrated_lufs":-18.55,"true_peak_dbtp":-12.84,"lra_lu":0.0,"mode":"ebu_r128"}');
INSERT INTO "media_assets" VALUES('46fb1d8d-ee82-4a35-b2f5-073b677b9d87',-8339065942463103002,'8df5888074b3d13a52107fe6930891bbd2fe6a87da7da6ff8ae313114f5c53dc','D:/Media/library\videos\tainia_dokimis_46fb1d8d-ee82-4a35-b2f5-073b677b9d87.mp4',30000,2000,20000,'12','TP','ready','Ταινία δοκιμής','/',1,25.0,25,1,750,50,0,'[]','[0,2000,4000,6000,8000,10000,12000,14000,16000,18000,20000,22000,24000,26000,28000]',NULL,NULL,NULL,NULL,'{"passed":true,"blocking_errors":0,"warnings_count":0,"findings":[]}','{"integrated_lufs":-18.76,"true_peak_dbtp":-16.08,"lra_lu":0.0,"mode":"ebu_r128"}');
INSERT INTO "media_assets" VALUES('a7694e89-ed3d-4e2e-b9ab-2bf976265c59',5335950904597956075,'c353a791a22b592b2cdb5871c2a7645eb92b782b53b5b555a8ffc4220cd10051','D:/Media/library\videos\sd_clip_a7694e89-ed3d-4e2e-b9ab-2bf976265c59.mp4',8000,0,8000,'NONE','None','ready','SD μετονομασμένο','/Εκπομπές',1,25.0,25,1,200,50,0,'[]','[0,2000,4000,6000]',NULL,NULL,NULL,NULL,'{"passed":true,"blocking_errors":0,"warnings_count":0,"findings":[]}','{"integrated_lufs":-18.75,"true_peak_dbtp":-12.89,"lra_lu":0.0,"mode":"ebu_r128"}');
INSERT INTO "media_assets" VALUES('e7513c8f-8f6b-4add-93ba-a59a4639a40a',7226246211029024706,'7cbd0d10a9f16e754ecd5c38931bb1e78c80762e64e6aaedb5305517197784ca','D:/Media/library\videos\interlaced_1080i50_e7513c8f-8f6b-4add-93ba-a59a4639a40a.mp4',12000,1000,7960,'NONE','None','ready','Interlaced 1080i50','/',1,25.0,25,1,300,50,0,'[]','[0,2000,4000,6000,8000,10000]',NULL,NULL,NULL,NULL,'{"passed":true,"blocking_errors":0,"warnings_count":0,"findings":[]}','{"integrated_lufs":-18.75,"true_peak_dbtp":-15.32,"lra_lu":0.0,"mode":"ebu_r128"}');
INSERT INTO "media_assets" VALUES('48cda157-f9c5-4d94-8e23-053ec6ea12b4',-8339065942463103002,NULL,'D:/Media/library\videos\tainia_dokimis_46fb1d8d-ee82-4a35-b2f5-073b677b9d87.mp4',30000,5000,9000,'NONE','None','ready','Μέρος Α','/',1,25.0,25,1,750,50,0,'["trim_in_not_keyframe_aligned"]','[0,2000,4000,6000,8000,10000,12000,14000,16000,18000,20000,22000,24000,26000,28000]',NULL,NULL,'46fb1d8d-ee82-4a35-b2f5-073b677b9d87',NULL,'{"passed":true,"blocking_errors":0,"warnings_count":0,"findings":[]}','{"integrated_lufs":-18.76,"true_peak_dbtp":-16.08,"lra_lu":0.0,"mode":"ebu_r128"}');
CREATE TABLE registry_meta (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
INSERT INTO "registry_meta" VALUES('registry_id','da7fa6f1-aaaf-4007-bc86-9bb048be5534');
CREATE TABLE source_hash_cache (
            path        TEXT PRIMARY KEY NOT NULL,
            size_bytes  INTEGER NOT NULL,
            mtime_secs  INTEGER NOT NULL,
            fingerprint INTEGER NOT NULL,
            sha256      TEXT NOT NULL,
            hashed_at   TEXT NOT NULL
        );
INSERT INTO "source_hash_cache" VALUES('D:/Media/ingest\Broken.mp4',300000,1798344757,4168286252756164529,'37c6d95a4e02c58327275d8df9a3ad5ea9aace937221fd9de71ea69bd08cf020','2026-12-27T04:12:59.631325100+00:00');
INSERT INTO "source_hash_cache" VALUES('D:/Media/ingest\Film 23976.mp4',17864673,1798344756,-4498420819149329543,'4cb30e6a8fbc4803674f55522f72ea69786b5d81994ad9bb534ee15683c5a068','2026-12-27T04:12:59.687247500+00:00');
INSERT INTO "source_hash_cache" VALUES('D:/Media/ingest\Ταινία δοκιμής.mp4',64745559,1798344753,-8339065942463103002,'8df5888074b3d13a52107fe6930891bbd2fe6a87da7da6ff8ae313114f5c53dc','2026-12-27T04:12:59.960183800+00:00');
INSERT INTO "source_hash_cache" VALUES('D:/Media/ingest\SD clip.mp4',3388223,1798344755,5335950904597956075,'c353a791a22b592b2cdb5871c2a7645eb92b782b53b5b555a8ffc4220cd10051','2026-12-27T04:13:03.748636700+00:00');
INSERT INTO "source_hash_cache" VALUES('D:/Media/ingest\Interlaced 1080i50.mp4',23452478,1798344755,7226246211029024706,'7cbd0d10a9f16e754ecd5c38931bb1e78c80762e64e6aaedb5305517197784ca','2026-12-27T04:13:07.168710+00:00');
CREATE TABLE transcode_jobs (
            id TEXT PRIMARY KEY NOT NULL,
            input_path TEXT NOT NULL,
            output_path TEXT,
            profile TEXT NOT NULL,
            uuid TEXT,
            state TEXT NOT NULL,
            phase TEXT NOT NULL,
            progress REAL NOT NULL DEFAULT 0.0,
            current_stage TEXT NOT NULL,
            duration_secs REAL NOT NULL DEFAULT 0.0,
            error TEXT,
            error_category TEXT,
            stderr_log_json TEXT,
            attempt INTEGER NOT NULL DEFAULT 1,
            max_attempts INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            started_at TEXT,
            finished_at TEXT,
            fingerprint INTEGER,
            request_hash TEXT,
            worker_id TEXT,
            leased_until TEXT,
            heartbeat_at TEXT,
            cancel_requested BOOLEAN NOT NULL DEFAULT 0,
            source_frame_count INTEGER NOT NULL DEFAULT 0,
            current_frame INTEGER NOT NULL DEFAULT 0,
            encode_fps REAL NOT NULL DEFAULT 0.0,
            encode_bitrate TEXT NOT NULL DEFAULT '',
            encode_speed TEXT NOT NULL DEFAULT '',
            current_time_ms INTEGER NOT NULL DEFAULT 0,
            duration_ms INTEGER NOT NULL DEFAULT 0
        );
INSERT INTO "transcode_jobs" VALUES('4b4b1915-d0c4-45a3-a8e2-85917b96e3ea','D:/Media/ingest\Broken.mp4',NULL,'pending','0c5f688b-77db-4b49-b28b-a48971de3b66','Failed','failed',0.0,'Failed',0.0,'Probe: ffprobe failed: ','probe_failure',NULL,1,1,'2026-12-27T04:12:59.640909+00:00','2026-12-27T04:12:59.641413500+00:00','2026-12-27T04:12:59.751086800+00:00',4168286252756164529,NULL,NULL,NULL,NULL,0,0,0,0.0,'','',0,0);
INSERT INTO "transcode_jobs" VALUES('c3ce917e-0c96-4e14-949b-2a464754c6a3','D:/Media/ingest\Film 23976.mp4','D:/Media/library\videos\film_23976_cdc3bdf5-e481-4293-a41a-6510d35b8626.mp4','ProfileB','cdc3bdf5-e481-4293-a41a-6510d35b8626','Completed','completed',100.0,'Completed',10.01,NULL,NULL,NULL,1,2,'2026-12-27T04:12:59.693241+00:00','2026-12-27T04:12:59.693250800+00:00','2026-12-27T04:13:03.735814200+00:00',-4498420819149329543,'c1926619407feb79',NULL,NULL,NULL,0,240,240,0.0,'','',10010,10010);
INSERT INTO "transcode_jobs" VALUES('abb3a7c8-865a-47bb-b2b2-b54e9bf3e576','D:/Media/ingest\Ταινία δοκιμής.mp4','D:/Media/library\videos\tainia_dokimis_46fb1d8d-ee82-4a35-b2f5-073b677b9d87.mp4','ProfileA','46fb1d8d-ee82-4a35-b2f5-073b677b9d87','Completed','completed',100.0,'Completed',30.0,NULL,NULL,NULL,1,2,'2026-12-27T04:12:59.623847+00:00','2026-12-27T04:12:59.966487+00:00','2026-12-27T04:13:09.430645900+00:00',-8339065942463103002,'8c45afb524b07fe6','worker-46fb1d8d','2026-12-27T04:13:16.423228800+00:00','2026-12-27T04:13:06.423228800+00:00',0,750,750,0.0,'','',30000,30000);
INSERT INTO "transcode_jobs" VALUES('767930db-31c7-47a3-af43-504e193ba3b7','D:/Media/ingest\SD clip.mp4','D:/Media/library\videos\sd_clip_a7694e89-ed3d-4e2e-b9ab-2bf976265c59.mp4','ProfileC','a7694e89-ed3d-4e2e-b9ab-2bf976265c59','Completed','completed',100.0,'Completed',8.0,NULL,NULL,NULL,1,2,'2026-12-27T04:12:59.626368600+00:00','2026-12-27T04:13:03.751876500+00:00','2026-12-27T04:13:07.089434700+00:00',5335950904597956075,'4a0d1b139f6545eb',NULL,NULL,NULL,0,200,200,0.0,'','',8000,8000);
INSERT INTO "transcode_jobs" VALUES('ba464a8d-a3df-4396-9e7d-7644b8645b4e','D:/Media/ingest\Interlaced 1080i50.mp4','D:/Media/library\videos\interlaced_1080i50_e7513c8f-8f6b-4add-93ba-a59a4639a40a.mp4','ProfileB','e7513c8f-8f6b-4add-93ba-a59a4639a40a','Completed','completed',100.0,'Completed',12.0,NULL,NULL,NULL,1,2,'2026-12-27T04:12:59.626422900+00:00','2026-12-27T04:13:07.174312900+00:00','2026-12-27T04:13:11.090330200+00:00',7226246211029024706,'6448c8a483c03fc2',NULL,NULL,NULL,0,300,300,0.0,'','',12000,12000);
CREATE TABLE virtual_folder_colors (
            virtual_folder TEXT PRIMARY KEY,
            color          TEXT NOT NULL
        );
INSERT INTO "virtual_folder_colors" VALUES('/Εκπομπές','#22c55e');
CREATE INDEX idx_transcode_jobs_state_phase ON transcode_jobs(state, phase);
CREATE INDEX idx_transcode_jobs_request_hash ON transcode_jobs(request_hash);
CREATE INDEX idx_transcode_jobs_fingerprint ON transcode_jobs(fingerprint);
CREATE INDEX idx_transcode_jobs_leased_until ON transcode_jobs(leased_until);
CREATE TRIGGER trg_media_assets_ready_requires_mezzanine_insert
         BEFORE INSERT ON media_assets
         FOR EACH ROW WHEN NEW.status = 'ready' AND NEW.mezzanine_ok = 0
         BEGIN SELECT RAISE(ABORT, 'status ready requires mezzanine_ok'); END;
CREATE TRIGGER trg_media_assets_ready_requires_mezzanine_update
         BEFORE UPDATE ON media_assets
         FOR EACH ROW WHEN NEW.status = 'ready' AND NEW.mezzanine_ok = 0
         BEGIN SELECT RAISE(ABORT, 'status ready requires mezzanine_ok'); END;
CREATE INDEX idx_media_assets_fingerprint ON media_assets(fingerprint);
CREATE INDEX idx_media_assets_deleted_at ON media_assets(deleted_at);
CREATE INDEX idx_media_assets_status_deleted ON media_assets(status, deleted_at);
CREATE INDEX idx_media_assets_virtual_folder ON media_assets(virtual_folder);
CREATE INDEX idx_media_assets_current_path ON media_assets(current_path);
CREATE INDEX idx_transcode_jobs_created_at ON transcode_jobs(created_at);
CREATE INDEX idx_media_assets_qc_verdict_key ON media_assets(qc_verdict_key);
CREATE INDEX idx_media_assets_source_sha256 ON media_assets(source_sha256);
COMMIT;
