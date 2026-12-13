use super::*;
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingRequest {
    pub(super) project_id: String,
    pub(super) video: String,
    pub(super) replay_id: String,
    #[serde(default)]
    pub(super) rally_run_id: Option<String>,
    #[serde(skip)]
    pub(super) primary_scope: Option<crate::cpu_touches::PrimaryRallyScope>,
    pub(super) expected_source_sha256: String,
    pub(super) track_ids: Vec<u64>,
    #[serde(default)]
    pub(super) transient: bool,
    #[serde(default)]
    pub(super) reid_device: volley_inference::reid_openvino::ReidDevice,
}

const MAX_EMBEDDING_BATCH_TRACKS: usize = native_reid_cache::MAX_CACHE_BATCH_TRACKS;

async fn decode_track_crop(
    source: &Path,
    best_frame: u64,
    [x, y, w, h]: [u32; 4],
    analysis_offset: f64,
) -> Result<Vec<f32>, ApiError> {
    let secs = format!("{:.6}", analysis_offset + best_frame as f64 / 30.0);
    let vf = format!(
        "crop={w}:{h}:{x}:{y},scale={}:{}:flags=bilinear,format=bgr24",
        volley_inference::reid_openvino::WIDTH,
        volley_inference::reid_openvino::HEIGHT
    );
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-threads",
            "2",
            "-filter_threads",
            "1",
            "-ss",
            &secs,
            "-i",
        ])
        .arg(source)
        .args([
            "-vf",
            &vf,
            "-frames:v",
            "1",
            "-an",
            "-pix_fmt",
            "bgr24",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
    command.kill_on_drop(true);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(35),
        volley_media::ffmpeg_gpu::preferred_video_output(&mut command),
    )
    .await
    .map_err(|_| storage::bad_request("ReID video crop timed out"))?
    .map_err(|e| storage::bad_request(format!("FFmpeg ReID crop: {e}")))?;
    if !result.status.success()
        || result.stdout.len() != volley_inference::reid_openvino::PIXELS * 3
    {
        return Err(storage::bad_request(
            "Cannot decode an exact BGR Track ID crop",
        ));
    }
    let chw = volley_inference::reid_openvino::bgr24_to_nchw(&result.stdout)
        .map_err(storage::bad_request)?;
    Ok(chw)
}

const TRACK_CROP_WORKERS: usize = 4;

pub(super) struct CropRequest<T> {
    pub tag: T,
    pub frame: u64,
    pub crop: [u32; 4],
}

#[derive(Debug)]
pub(super) struct CropInput {
    pub chw: Vec<f32>,
    pub shared_rgb: bool,
}

pub(super) struct PreparedCrop<T> {
    pub tag: T,
    pub input: Result<CropInput, ApiError>,
}

pub(super) async fn prepare_track_crops<T: Send + 'static>(
    source: &Path,
    stamp: (u64, u128),
    offset: f64,
    shared: Option<&SharedReidCrops>,
    requests: Vec<CropRequest<T>>,
    mut progress: impl FnMut(usize),
) -> Result<Vec<PreparedCrop<T>>, ApiError> {
    let mut decoders = tokio::task::JoinSet::new();
    let mut completed = Vec::with_capacity(requests.len());
    for (position, request) in requests.into_iter().enumerate() {
        let CropRequest { tag, frame, crop } = request;
        if let Some(chw) = shared.and_then(|buffer| buffer.get(source, stamp, offset, frame, crop))
        {
            completed.push((
                position,
                PreparedCrop {
                    tag,
                    input: Ok(CropInput {
                        chw,
                        shared_rgb: true,
                    }),
                },
            ));
            progress(completed.len());
            continue;
        }
        let path = source.to_path_buf();
        decoders.spawn(async move {
            let input = decode_track_crop(&path, frame, crop, offset)
                .await
                .map(|chw| CropInput {
                    chw,
                    shared_rgb: false,
                });
            (position, PreparedCrop { tag, input })
        });
        if decoders.len() >= TRACK_CROP_WORKERS {
            let result = decoders
                .join_next()
                .await
                .ok_or_else(|| storage::internal("ReID decode worker disappeared"))?
                .map_err(|e| storage::internal(format!("ReID crop worker: {e}")))?;
            completed.push(result);
            progress(completed.len());
        }
    }
    while let Some(result) = decoders.join_next().await {
        completed.push(result.map_err(|e| storage::internal(format!("ReID crop worker: {e}")))?);
        progress(completed.len());
    }
    completed.sort_unstable_by_key(|(position, _)| *position);
    Ok(completed.into_iter().map(|(_, item)| item).collect())
}

pub async fn embeddings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EmbeddingRequest>,
) -> ApiResult<Value> {
    embeddings_with_crops(State(state), headers, Json(req), None, None).await
}

pub(super) async fn embeddings_with_crops(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EmbeddingRequest>,
    shared: Option<&SharedReidCrops>,
    progress: Option<(
        &Arc<super::reference_refresh::RefreshProgress>,
        usize,
        usize,
    )>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !valid_sha(&req.expected_source_sha256)
        || req.track_ids.is_empty()
        || req.track_ids.len() > MAX_EMBEDDING_BATCH_TRACKS
        || req.track_ids.iter().collect::<BTreeSet<_>>().len() != req.track_ids.len()
    {
        return Err(storage::bad_request(
            "Select 1–48 unique native Track IDs with exact source SHA-256",
        ));
    }
    let _reid_slot = state
        .reid_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(format!("ReID gate: {e}")))?;
    let repo = state.repository_root.clone();
    let fingerprint_repo = repo.clone();
    let before = tokio::task::spawn_blocking(move || {
        volley_inference::reid_openvino::fingerprint(&fingerprint_repo)
    })
    .await
    .map_err(|e| storage::internal(format!("ReID fingerprint task: {e}")))?
    .map_err(storage::bad_request)?;
    let cache_scope = native_reid_cache::CacheScope {
        project_id: req.project_id.clone(),
        video: req.video.clone(),
        replay_id: req.replay_id.clone(),
        replay_sha256: req.expected_source_sha256.clone(),
        model_fingerprint: before.clone(),
    };
    let expected_sha = req.expected_source_sha256.clone();
    // Legacy full-replay vectors may come from intermissions. Scoped requests
    // must decode a real frame within play, even if a legacy vector is cached.
    let transient = req.transient;
    let reid_device = req.reid_device;
    let scope_requires_new_embedding =
        req.rally_run_id.is_some() || req.primary_scope.is_some() || transient;
    let planned_state = state.clone();
    let (source_file, source_stamp, replay_file, replay_stamp, crops, evidence, analysis_offset) =
        tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
            let _guard = project_guard::write_guard(&planned_state, &req.project_id)?;
            let ctx = source_for_reid(
                &planned_state,
                &req.project_id,
                &req.video,
                &req.replay_id,
                req.rally_run_id.as_deref(),
                req.primary_scope.as_ref(),
            )?;
            if ctx.source_sha != req.expected_source_sha256 {
                return Err(storage::conflict(
                    "CPU replay changed; refresh the native Track IDs",
                ));
            }
            let plan = preparation::plan_for(&planned_state, &req.project_id, &req.video)?;
            let file = plan
                .ready_path()
                .ok_or_else(|| storage::bad_request("Verified video is unavailable"))?;
            let video = volley_media::probe(file).map_err(storage::bad_request)?;
            let mut crops = Vec::new();
            for id in &req.track_ids {
                if !ctx.known.contains_number(*id) {
                    return Err(storage::bad_request(
                        "Track ID not found in this verified replay",
                    ));
                }
                let info = ctx.tracks.get(id).ok_or_else(|| {
                    storage::bad_request("Track ID lacks a recorded bounding box")
                })?;
                let crop = crop_box(info.best_box, video.width, video.height)
                    .map_err(storage::bad_request)?;
                crops.push((*id, info.best_frame, crop));
            }
            let stamp = inference_stream::source_stamp(file).map_err(storage::bad_request)?;
            let replay_dir = projects::project_root(&planned_state)
                .join(&req.project_id)
                .join("native_cpu_replays")
                .join(&req.replay_id);
            let replay_file = safe_file(&replay_dir, "tracked_frames.jsonl", MAX_EVIDENCE)
                .map_err(storage::bad_request)?;
            let stat = fs::metadata(&replay_file)
                .map_err(|e| storage::bad_request(format!("CPU replay disappeared: {e}")))?;
            let replay_stamp = (stat.len(), stat.modified().ok());
            Ok((
                file.to_path_buf(),
                stamp,
                replay_file,
                replay_stamp,
                crops,
                ctx.evidence,
                ctx.analysis_offset_sec,
            ))
        })
        .await
        .map_err(|e| storage::internal(format!("ReID source check task: {e}")))??;
    let cache_root = state.data_root.clone();
    let read_scope = cache_scope.clone();
    let cache =
        tokio::task::spawn_blocking(move || native_reid_cache::read(&cache_root, &read_scope))
            .await
            .map_err(|e| storage::internal(format!("ReID cache read task: {e}")))?
            .map_err(storage::bad_request)?;
    let cache_invalidated = cache.invalidated;
    let mut crop_provenance = crops
        .iter()
        .map(|(id, frame, crop)| {
            (
                *id,
                native_reid_cache::CropProvenance {
                    frame: *frame,
                    crop: *crop,
                    shared_rgb: false,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut selected = BTreeMap::<u64, Vec<f32>>::new();
    for (id, _, _) in &crops {
        let verified_crop = cache
            .provenance
            .get(id)
            .zip(crop_provenance.get(id))
            .is_some_and(|(saved, requested)| {
                saved.frame == requested.frame && saved.crop == requested.crop
            });
        if !scope_requires_new_embedding || verified_crop {
            if let Some(vector) = cache.vectors.get(id) {
                selected.insert(*id, vector.clone());
            }
        }
    }
    let cached_count = selected.len();
    let _decode_slot = state
        .preview_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(format!("ReID media slot: {e}")))?;
    let requests = crops
        .iter()
        .filter(|(id, _, _)| !selected.contains_key(id))
        .map(|&(id, frame, crop)| CropRequest {
            tag: (id, frame),
            frame,
            crop,
        })
        .collect();
    let crop_total = crops.len().saturating_sub(cached_count);
    let report_crops = |done: usize| {
        if let Some((progress, base, total)) = progress {
            let fraction =
                (base as f64 + cached_count as f64 + 0.5 * done as f64) / total.max(1) as f64;
            progress.update_with_track_work(
                "track_crops",
                Some((done, crop_total)),
                Some(fraction),
            );
        }
    };
    report_crops(0);
    let prepared = prepare_track_crops(
        &source_file,
        source_stamp,
        analysis_offset,
        shared,
        requests,
        report_crops,
    )
    .await?;
    if let Some((progress, base, total)) = progress {
        let fraction =
            (base as f64 + cached_count as f64 + 0.5 * crop_total as f64) / total.max(1) as f64;
        progress.update_with_track_work(
            "compare_tracks",
            Some((base + cached_count, total)),
            Some(fraction),
        );
    }
    let mut frames = Vec::with_capacity(prepared.len());
    for PreparedCrop {
        tag: (id, frame),
        input,
    } in prepared
    {
        let input = input?;
        if let Some(provenance) = crop_provenance.get_mut(&id) {
            provenance.shared_rgb = input.shared_rgb;
        }
        frames.push((id, frame, input.chw));
    }
    let computed = if frames.is_empty() {
        Vec::<(u64, Vec<f32>)>::new()
    } else {
        let library = std::env::var("VOLLEY_OPENVINO_C_LIB").map_err(|_| {
            storage::bad_request(
                "Native OpenVINO C runtime is not configured: set VOLLEY_OPENVINO_C_LIB",
            )
        })?;
        let feature_progress =
            progress.map(|(progress, base, total)| (Arc::clone(progress), base, total));
        tokio::task::spawn_blocking(move || -> Result<Vec<(u64, Vec<f32>)>, ApiError> {
            let inputs: Vec<&[f32]> = frames.iter().map(|(_, _, chw)| chw.as_slice()).collect();
            let vectors = volley_inference::reid_openvino::infer_batch_on_with_progress(
                &repo,
                Path::new(&library),
                &inputs,
                reid_device,
                |done| {
                    if let Some((progress, base, total)) = &feature_progress {
                        let fraction = (*base as f64
                            + cached_count as f64
                            + 0.5 * (crop_total as f64 + done as f64))
                            / (*total).max(1) as f64;
                        progress.update_with_track_work(
                            "compare_tracks",
                            Some((*base + cached_count + done, *total)),
                            Some(fraction),
                        );
                    }
                },
            )
            .map_err(storage::bad_request)?;
            Ok(frames
                .into_iter()
                .zip(vectors)
                .map(|((id, _, _), vector)| (id, vector))
                .collect())
        })
        .await
        .map_err(|e| storage::internal(format!("ReID native inference task: {e}")))??
    };
    let check_replay = replay_file.clone();
    let check_source = source_file.clone();
    let check_repo = state.repository_root.clone();
    let expected_before = before.clone();
    tokio::task::spawn_blocking(move || {
        let replay_stat = fs::metadata(&check_replay)
            .map_err(|_| storage::conflict("CPU replay disappeared during ReID inference"))?;
        if (replay_stat.len(), replay_stat.modified().ok()) != replay_stamp
            || inference_stream::source_stamp(&check_source).map_err(storage::bad_request)?
                != source_stamp
            || volley_inference::reid_openvino::fingerprint(&check_repo)
                .map_err(storage::bad_request)?
                != expected_before
        {
            return Err(storage::conflict(
                "Video or ReID weights changed during feature extraction",
            ));
        }
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|e| storage::internal(format!("ReID recheck task: {e}")))??;
    let computed_count = computed.len();
    let persisted = if state.writes_enabled && !transient && !computed.is_empty() {
        let writer = state.clone();
        let scope = cache_scope.clone();
        let vectors = computed.clone();
        let crops = vectors
            .iter()
            .filter_map(|(id, _)| crop_provenance.get(id).cloned().map(|crop| (*id, crop)))
            .collect::<BTreeMap<_, _>>();
        let source_path = source_file.clone();
        let replay_path = replay_file.clone();
        tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
            let _guard = project_guard::write_guard(&writer, &scope.project_id)?;
            let stat = fs::metadata(&replay_path)
                .map_err(|_| storage::conflict("ReID replay disappeared before cache commit"))?;
            if (stat.len(), stat.modified().ok()) != replay_stamp
                || inference_stream::source_stamp(&source_path).map_err(storage::bad_request)?
                    != source_stamp
                || volley_inference::reid_openvino::fingerprint(&writer.repository_root)
                    .map_err(storage::bad_request)?
                    != scope.model_fingerprint
            {
                return Err(storage::conflict(
                    "Native ReID source/model changed before cache commit",
                ));
            }
            native_reid_cache::merge_with_crops(&writer.data_root, &scope, &vectors, &crops)
                .map_err(storage::bad_request)?;
            Ok(())
        })
        .await
        .map_err(|e| storage::internal(format!("Native ReID cache task: {e}")))??;
        true
    } else {
        false
    };
    for (id, vector) in computed {
        selected.insert(id, vector);
    }
    let generated = crops
        .iter()
        .map(|(id, frame, _)| -> Result<Value, ApiError> {
            let vector = selected.get(id).ok_or_else(|| {
                storage::internal("Verified ReID feature missing from source/cache")
            })?;
            Ok(json!({
                "track_id":id,
                "best_frame":frame,
                "dimensions":vector.len(),
                "vector":vector,
                "cache_hit":cache.vectors.contains_key(id),
                "confirmed_athlete_identity":false
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let source_kind = evidence.source_kind();
    Ok(Json(json!({
        "schema":"volley-native-reid-features/1",
        "source_replay_sha256":expected_sha,
        "evidence_source":evidence,
        "model":volley_inference::reid_openvino::MODEL_NAME,
        "model_fingerprint":before,
        "preprocessing":volley_inference::reid_openvino::PREPROCESS,
        "source_kind":source_kind,
        "dimensions":volley_inference::reid_openvino::DIMENSIONS,
        "embedding_count":generated.len(),
        "cache_hits":cached_count,
        "computed_count":computed_count,
        "cache_invalidated":cache_invalidated,
        "cache_persisted":persisted,
        "features":generated,
        "similarity_type":"cosine_similarity_not_probability",
        "identities_confirmed":false,
        "automatic_reid_binding":false
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use volley_inference::reid_openvino::{self, ReidDevice};

    async fn baseline_crop(source: &Path, frame: u64, [x, y, w, h]: [u32; 4]) -> Vec<f32> {
        let sec = format!("{:.6}", frame as f64 / 30.0);
        let filter = format!("crop={w}:{h}:{x}:{y},scale=128:256:flags=bilinear,format=bgr24");
        let output = tokio::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                &sec,
                "-i",
            ])
            .arg(source)
            .args([
                "-vf",
                &filter,
                "-frames:v",
                "1",
                "-an",
                "-pix_fmt",
                "bgr24",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        reid_openvino::bgr24_to_nchw(&output.stdout).unwrap()
    }

    async fn crop_batch(
        source: &Path,
        samples: &[(u64, [u32; 4])],
        optimized: bool,
    ) -> Vec<Vec<f32>> {
        if optimized {
            let stamp = inference_stream::source_stamp(source).unwrap();
            let requests = samples
                .iter()
                .enumerate()
                .map(|(tag, &(frame, crop))| CropRequest { tag, frame, crop })
                .collect();
            return prepare_track_crops(source, stamp, 0.0, None, requests, |_| {})
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.input.unwrap().chw)
                .collect();
        }
        let mut jobs = tokio::task::JoinSet::new();
        let mut results = BTreeMap::new();
        for (i, &(frame, crop)) in samples.iter().enumerate() {
            let path = source.to_path_buf();
            jobs.spawn(async move {
                let input = baseline_crop(&path, frame, crop).await;
                (i, input)
            });
            if jobs.len() >= 4 {
                let (i, input) = jobs.join_next().await.unwrap().unwrap();
                results.insert(i, input);
            }
        }
        while let Some(result) = jobs.join_next().await {
            let (i, input) = result.unwrap();
            results.insert(i, input);
        }
        results.into_values().collect()
    }

    #[tokio::test]
    async fn manual_and_analysis_use_identical_order_and_crop_fallback() {
        let root =
            std::env::temp_dir().join(format!("volley-reid-common-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let source = root.join("fixture.mp4");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x256:rate=30:duration=0.5",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-y",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let bbox = [0.2, 0.1, 0.8, 0.9];
        let crop = crop_box(bbox, 320, 256).unwrap();
        let stamp = inference_stream::source_stamp(&source).unwrap();
        let requested = [8, 3, 11, 6, 2, 5];
        let requests = || {
            requested
                .iter()
                .enumerate()
                .map(|(tag, &frame)| CropRequest { tag, frame, crop })
                .collect()
        };
        let empty = SharedReidCrops::new(1).unwrap();
        empty.bind(&source, 0.0).unwrap();
        let manual = prepare_track_crops(&source, stamp, 0.0, None, requests(), |_| {})
            .await
            .unwrap();
        let mut steps = Vec::new();
        let analysis = prepare_track_crops(&source, stamp, 0.0, Some(&empty), requests(), |n| {
            steps.push(n)
        })
        .await
        .unwrap();
        assert_eq!(steps, (1..=requested.len()).collect::<Vec<_>>());
        for (index, (a, b)) in manual.iter().zip(&analysis).enumerate() {
            assert_eq!(a.tag, index);
            assert_eq!(b.tag, index);
            let a = a.input.as_ref().unwrap();
            let b = b.input.as_ref().unwrap();
            assert!(!a.shared_rgb && !b.shared_rgb);
            assert_eq!(a.chw, b.chw);
        }
        let shared = SharedReidCrops::new(1).unwrap();
        shared.bind(&source, 0.0).unwrap();
        volley_media::raw_decoder::decode_original_frames(
            &source,
            15,
            &std::sync::atomic::AtomicBool::new(false),
            |frame, rgb, w, h| {
                if frame == 3 {
                    shared.capture(frame, rgb, w, h, &[bbox])?;
                }
                Ok(())
            },
        )
        .unwrap();
        let mut steps = Vec::new();
        let mixed = prepare_track_crops(&source, stamp, 0.0, Some(&shared), requests(), |n| {
            steps.push(n)
        })
        .await
        .unwrap();
        assert_eq!(steps, (1..=requested.len()).collect::<Vec<_>>());
        for (index, (a, b)) in manual.iter().zip(&mixed).enumerate() {
            assert_eq!(a.tag, b.tag);
            let b = b.input.as_ref().unwrap();
            assert_eq!(b.shared_rgb, requested[index] == 3);
            if b.shared_rgb {
                assert_eq!(b.chw, shared.get(&source, stamp, 0.0, 3, crop).unwrap());
            } else {
                assert_eq!(a.input.as_ref().unwrap().chw, b.chw);
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    #[ignore = "Requires Windows native CUDA/ORT and FFmpeg; isolated synthetic 4K benchmark"]
    async fn independent_reid_refresh_benchmark() {
        let root = std::env::temp_dir().join(format!(
            "volley-reid-refresh-bench-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&root).unwrap();
        let source = root.join("fixture.mp4");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=3840x2160:rate=30",
                "-t",
                "5",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "60",
                "-pix_fmt",
                "yuv420p",
                "-threads",
                "4",
                "-y",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let samples = (0..24_u32)
            .map(|i| {
                (
                    u64::from(5 + i * 5),
                    [
                        50 + i * 89 % 2400,
                        60 + i * 43 % 1100,
                        400 + i % 3 * 16,
                        720,
                    ],
                )
            })
            .collect::<Vec<_>>();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let library = std::env::var("VOLLEY_OPENVINO_C_LIB").unwrap();
        let infer = |inputs: &[Vec<f32>]| {
            let refs = inputs.iter().map(Vec::as_slice).collect::<Vec<_>>();
            reid_openvino::infer_batch_on(&repo, Path::new(&library), &refs, ReidDevice::Gpu)
                .unwrap()
        };
        let warm = decode_track_crop(&source, samples[0].0, samples[0].1, 0.0)
            .await
            .unwrap();
        assert_eq!(infer(&[warm]).len(), 1);
        let scope = native_reid_cache::CacheScope {
            project_id: "123456abcdef".into(),
            video: "fixture.mp4".into(),
            replay_id: "0123456789abcdef0123456789abcdef".into(),
            replay_sha256: "a".repeat(64),
            model_fingerprint: reid_openvino::fingerprint(&repo).unwrap(),
        };
        let stamp = inference_stream::source_stamp(&source).unwrap();
        let keys = samples
            .iter()
            .map(|&(frame, crop)| {
                native_reid_cache::independent_key(
                    &scope,
                    &source,
                    stamp,
                    0.0,
                    frame,
                    crop,
                    "seek_ffmpeg_v1",
                )
            })
            .collect::<Vec<_>>();
        let mut baseline_times = Vec::new();
        let mut optimized_times = Vec::new();
        let mut cache_times = Vec::new();
        for iteration in 0..3 {
            let mut baseline = None;
            let mut optimized = None;
            for opt in [iteration % 2 == 1, iteration % 2 == 0] {
                let start = Instant::now();
                let crops = crop_batch(&source, &samples, opt).await;
                let vectors = infer(&crops);
                if opt {
                    let cache = keys
                        .iter()
                        .cloned()
                        .zip(vectors.iter().cloned())
                        .collect::<BTreeMap<_, _>>();
                    native_reid_cache::merge_independent(&root, &scope, &cache).unwrap();
                    optimized_times.push(start.elapsed().as_secs_f64());
                    let start = Instant::now();
                    let loaded = native_reid_cache::read_independent(&root, &scope).unwrap();
                    let restored = keys
                        .iter()
                        .map(|key| loaded[key].clone())
                        .collect::<Vec<_>>();
                    cache_times.push(start.elapsed().as_secs_f64());
                    assert_eq!(restored, vectors);
                    optimized = Some((crops, vectors));
                } else {
                    baseline_times.push(start.elapsed().as_secs_f64());
                    baseline = Some((crops, vectors));
                }
            }
            let (base_crops, base_vectors) = baseline.unwrap();
            let (new_crops, new_vectors) = optimized.unwrap();
            assert_eq!(base_crops, new_crops);
            assert_eq!(base_vectors, new_vectors);
        }
        baseline_times.sort_by(f64::total_cmp);
        optimized_times.sort_by(f64::total_cmp);
        cache_times.sort_by(f64::total_cmp);
        println!("REID_BENCH crops=24 baseline={:.6}s optimized={:.6}s disk_reload={:.6}s pixels_exact=true vectors_exact=true", baseline_times[1], optimized_times[1], cache_times[1]);
        fs::remove_dir_all(root).unwrap();
    }
}
