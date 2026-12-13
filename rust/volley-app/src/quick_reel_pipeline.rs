//! One fresh GPU -> CPU -> original-media FFmpeg pipeline PER Quick Reel run.
//! Reuses only the project's canonical stage implementations and global
//! prepared media; the transient virtual project is contained in Quick Reel.
//! Never writes to real project registries or analysis caches.
use super::*;
/// Transient worker registry under quick_reels/<uuid>/pipeline only:
/// never adds a real project or consumes previously analyzed results.
pub(super) struct RunWorkspace {
    pub(super) project_id: String,
    pub(super) aliases: Vec<String>,
    pub(super) app: Arc<AppState>,
}
pub(super) fn create_run_workspace(
    original: &AppState,
    run: &PreparedRun,
) -> Result<RunWorkspace, ApiError> {
    if !is_id(&run.id) || run.sources.is_empty() || run.sources.len() != run.plans.len() {
        return Err(storage::bad_request("Invalid Quick Reel source set"));
    }
    let pipeline = run.root.join("pipeline");
    fs::create_dir(&pipeline)
        .map_err(|e| storage::internal(format!("Quick Reel pipeline: {e}")))?;
    let projects = pipeline.join("projects");
    fs::create_dir(&projects)
        .map_err(|e| storage::internal(format!("Quick Reel projects: {e}")))?;
    let project_id = run.id[..12].to_owned();
    fs::create_dir(projects.join(&project_id))
        .map_err(|e| storage::internal(format!("Quick Reel internal project: {e}")))?;
    let mut aliases = Vec::new();
    let mut names = Map::new();
    let mut ids = Map::new();
    for (index, (src, plan)) in run.sources.iter().zip(&run.plans).enumerate() {
        let canonical = verify_source(src)?;
        if plan.source != canonical || plan.ready_path().is_none() {
            return Err(storage::conflict(
                "Quick Reel original or prepared cache changed",
            ));
        }
        let ext = Path::new(&src.name)
            .extension()
            .and_then(|s| s.to_str())
            .ok_or_else(|| storage::bad_request("Quick Reel video extension missing"))?;
        let alias = format!("quick_{index:02}.{ext}");
        storage::video_name(&alias)?;
        names.insert(alias.clone(), json!(src.source));
        ids.insert(alias.clone(), json!(src.id));
        aliases.push(alias);
    }
    storage::write_json_atomic(
        &projects.join("projects.json"),
        &json!({"projects":[{
            "id":project_id,"videos":aliases,"quick_reel_internal":true,
            "quick_reel_run_id":run.id,"source_paths":names,"source_ids":ids
        }]}),
    )?;
    let music = pipeline.join("uploads").join("music");
    fs::create_dir_all(&music)
        .map_err(|e| storage::internal(format!("Quick Reel audio folder: {e}")))?;
    let name = Path::new(&run.audio)
        .file_name()
        .ok_or_else(|| storage::bad_request("Missing Quick Reel audio file name"))?;
    let target = music.join(name);
    fs::copy(&run.audio, &target)
        .map_err(|e| storage::internal(format!("Quick Reel audio copy: {e}")))?;
    if !volley_media::montage::soundtrack_is_audio(&target).map_err(storage::bad_request)? {
        return Err(storage::conflict("Quick Reel soundtrack changed"));
    }
    let app = Arc::new(AppState {
        repository_root: original.repository_root.clone(),
        data_root: pipeline,
        writes_enabled: true,
        montage: montage::MontageManager::new(),
        preparation: preparation::PreparationManager::new(),
        preview_limit: tokio::sync::Semaphore::new(1),
        touch_limit: tokio::sync::Semaphore::new(1),
        continuity_limit: tokio::sync::Semaphore::new(1),
        reid_limit: tokio::sync::Semaphore::new(1),
        identity_limit: tokio::sync::Semaphore::new(1),
        statistics_limit: tokio::sync::Semaphore::new(1),
        marks_limit: tokio::sync::Semaphore::new(1),
        quick_reel: QuickReelManager::new(),
        inference_limit: tokio::sync::Semaphore::new(1),
        full_inference: inference_full::FullInferenceManager::new(),
    });
    Ok(RunWorkspace {
        project_id,
        aliases,
        app,
    })
}
fn reason(error: ApiError) -> String {
    error.1 .0["error"]
        .as_str()
        .unwrap_or("Video processing error")
        .to_owned()
}
fn stage_status(
    run: &PreparedRun,
    videos: &[Value],
    stage: &str,
    index: u8,
    pct: f64,
) -> Result<(), String> {
    save_status(
        run,
        &running_json(run, "running", stage, index, pct, videos, None),
    )
    .map_err(reason)
}
#[derive(Debug, Clone)]
pub(super) struct RankedRally {
    pub(super) video: String,
    pub(super) ball_job_id: String,
    pub(super) start: u64,
    pub(super) end: u64,
}

pub(super) fn best_quick_rallies(
    mut proposals: Vec<RankedRally>,
    target_frames: u64,
) -> Vec<RankedRally> {
    proposals.retain(|row| row.end >= row.start);
    proposals.sort_by(|a, b| {
        (b.end - b.start)
            .cmp(&(a.end - a.start))
            .then_with(|| a.video.cmp(&b.video))
            .then_with(|| a.start.cmp(&b.start))
    });
    let mut remaining = target_frames;
    let mut selected = Vec::new();
    for mut row in proposals.into_iter().take(montage::MAX_CLIPS) {
        if remaining == 0 {
            break;
        }
        let frames = (row.end - row.start + 1).min(remaining);
        row.end = row.start + frames - 1;
        remaining -= frames;
        selected.push(row);
    }
    selected
}

async fn quick_analysis(
    work: &RunWorkspace,
    run: &PreparedRun,
    videos: &[Value],
    index: usize,
    cancelled: &watch::Receiver<bool>,
    percentage: f64,
) -> Result<(inference_full::QuickRallyAnalysis, String, Value), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    if *cancelled.borrow() {
        return Err("cancelled".into());
    }
    let app = work.app.clone();
    let project = work.project_id.clone();
    let video = work.aliases[index].clone();
    let source = run.plans[index].source.clone();
    let duration = run.plans[index].duration_sec;
    let run = run.clone();
    let mut videos = videos.to_vec();
    let count = work.aliases.len() as f64;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let mut cancellation = cancelled.clone();
    let mut task = tokio::task::spawn_blocking(move || {
        let analysis = crate::studio_pipeline::run_quick_primary_rallies(
            &app,
            &project,
            &video,
            &source,
            duration,
            &worker_cancel,
            |fraction, _, _, data| {
                let (stage, stage_index, local) = match data {
                    Some(inference_full::JointProgressData::BallFinished) => {
                        ("Ball Stabilizer", 3, 0.80)
                    }
                    Some(inference_full::JointProgressData::RallyMask(_, _)) => {
                        ("Rally Detector", 3, 1.0)
                    }
                    _ if fraction >= 0.3999995 => ("Rally Detector", 3, 0.90),
                    _ if fraction >= 0.399999 => ("Ball Stabilizer", 3, 0.80),
                    _ => ("VballNetV4c", 2, 0.8 * (fraction / 0.4).clamp(0.0, 1.0)),
                };
                videos[index]["state"] = json!(stage);
                videos[index]["progress"] = json!(local * 100.0);
                stage_status(
                    &run,
                    &videos,
                    &format!("{stage}: {}/{}", index + 1, count as usize),
                    stage_index,
                    percentage + local * 65.0 / count,
                )
            },
        )?;
        let evidence = crate::inference_fusion::verified_ball_samples(
            &app,
            &project,
            &video,
            &analysis.ball_job_id,
            || worker_cancel.load(Ordering::Acquire),
        )?;
        if evidence.frames != analysis.points.len() as u64 || evidence.samples.is_empty() {
            return Err(
                "Quick Reel canonical ball evidence does not match the rally trajectory".into(),
            );
        }
        Ok((analysis, evidence.sha256, evidence.original_source))
    });
    let outcome = tokio::select! {
        result = &mut task => result,
        changed = cancellation.changed() => {
            if changed.is_ok() && *cancellation.borrow() {
                cancel.store(true, Ordering::Release);
            }
            task.await
        }
    };
    outcome.map_err(|error| format!("Quick Reel primary analysis: {error}"))?
}

pub(super) fn camera_track_for_clip(
    points: &[Option<[f64; 2]>],
    start: u64,
    end: u64,
) -> Result<Vec<volley_media::montage::CameraPoint>, String> {
    use volley_media::montage::{CameraPoint, ANALYSIS_FPS};
    let slice = points
        .get(start as usize..=end as usize)
        .filter(|_| start <= end)
        .ok_or("Quick Reel camera interval outside stabilized trajectory")?;
    let track = slice
        .iter()
        .enumerate()
        .filter_map(|(frame, point)| {
            let [x, y] = (*point)?;
            if !x.is_finite()
                || !y.is_finite()
                || !(0.0..=1.0).contains(&x)
                || !(0.0..=1.0).contains(&y)
            {
                return None;
            }
            Some(CameraPoint {
                time_sec: frame as f64 / ANALYSIS_FPS,
                x,
                y,
            })
        })
        .collect::<Vec<_>>();
    if track.is_empty() {
        return Err("Quick Reel: no stabilized ball points in selected clip".into());
    }
    if track.len() <= 100 {
        return Ok(track);
    }
    Ok((0..100)
        .map(|i| track[i * (track.len() - 1) / 99].clone())
        .collect())
}

async fn quick_montage(
    work: &RunWorkspace,
    run: &PreparedRun,
    videos: &[Value],
    clips: Vec<SelectedClip>,
    camera_tracks: Option<Vec<Vec<volley_media::montage::CameraPoint>>>,
    cancelled: &watch::Receiver<bool>,
) -> Result<Value, String> {
    if *cancelled.borrow() {
        return Err("cancelled".into());
    }
    let audio = Path::new(&run.audio)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Quick Reel isolated soundtrack has no file name")?
        .to_owned();
    let proofs = clips
        .iter()
        .map(|clip| {
            let index = work
                .aliases
                .iter()
                .position(|alias| alias == &clip.video)
                .ok_or("Unknown Quick Reel source")?;
            Ok::<_, String>(videos[index]["ball_rally_evidence"]["original_source"].clone())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let layout = run.layout.montage_layout();
    let Json(start) = montage::start_native_montage(
        State(work.app.clone()),
        HeaderMap::new(),
        Json(montage::MontageRequest {
            materials: Vec::new(),
            preferred_rally_run_id: None,
            project_id: work.project_id.clone(),
            clips,
            audio_file: Some(audio),
            audio_volume: 40.0,
            encoder: Some("auto".into()),
            layout,
            include_recognition_data: false,
            target_duration_sec: Some(run.audio_duration),
            camera_zoom: 1.0,
            camera_tracks,
            verified_highlights: None,
            report_outro: None,
        }),
    )
    .await
    .map_err(reason)?;
    let job_id = start["job_id"]
        .as_str()
        .filter(|id| id.starts_with("montage_") && id.len() == 40)
        .ok_or("Quick Reel montage did not return a valid job")?
        .to_owned();
    let mut cancel_sent = false;
    loop {
        if *cancelled.borrow() && !cancel_sent {
            let _ = montage::native_cancel(
                State(work.app.clone()),
                HeaderMap::new(),
                Json(json!({"job_id":job_id})),
            )
            .await;
            cancel_sent = true;
        }
        let Json(status) = montage::native_status(State(work.app.clone())).await;
        if status["id"].as_str() != Some(job_id.as_str()) {
            return Err("Quick Reel montage switched to another job".into());
        }
        let pct = status["overall_percent"].as_f64().unwrap_or(0.0);
        stage_status(
            run,
            videos,
            "Монтаж оригинальных видео + AAC",
            4,
            85.0 + pct * 0.14,
        )?;
        match status["state"].as_str() {
            Some("complete") if !cancel_sent => break,
            Some("cancelled" | "failed" | "complete") if cancel_sent => {
                return Err("cancelled".into())
            }
            Some("cancelled" | "failed") => {
                return Err(format!(
                    "Quick Reel FFmpeg: {}",
                    status["error"]
                        .as_str()
                        .unwrap_or("No completed original-media montage")
                ))
            }
            Some("queued" | "running") => {}
            _ => return Err("Unexpected Quick Reel FFmpeg job state".into()),
        }
        tokio::time::sleep(Duration::from_millis(650)).await;
    }
    if *cancelled.borrow() {
        return Err("cancelled".into());
    }
    let folder = work
        .app
        .data_root
        .join("projects")
        .join(&work.project_id)
        .join("montages")
        .join(&job_id);
    let receipt = storage::read_json(&folder.join("selection.json"))
        .map_err(reason)?
        .ok_or("Quick Reel montage output receipt missing")?;
    if receipt["schema"] != "volley-rust-montage/1"
        || receipt["render_source"] != "original_recording"
        || receipt["layout"] != json!(layout)
        || (layout == VideoLayout::VerticalFollow
            && receipt["camera_tracking_sha_verified"] != true)
        || receipt["source_clips_native_resolution_verified"] != true
        || receipt["mp4_quality"]["has_audio"] != true
        || receipt["project_id"].as_str() != Some(work.project_id.as_str())
    {
        return Err(
            "Quick Reel MP4 did not pass native-source video/audio quality controls".into(),
        );
    }
    let originals = receipt["original_sources"]
        .as_array()
        .ok_or("Missing montage original proofs")?;
    if proofs
        .iter()
        .any(|expected| !originals.iter().any(|actual| &actual["proof"] == expected))
        || originals
            .iter()
            .any(|actual| !proofs.iter().any(|expected| expected == &actual["proof"]))
    {
        return Err("Quick Reel montage source differs from ball evidence".into());
    }
    let source = folder.join("montage.mp4");
    let target = run.root.join("quick_reel.mp4");
    if target.exists() {
        return Err("Quick Reel output already exists".into());
    }
    let copy_source = source.clone();
    let copy_target = target.clone();
    tokio::task::spawn_blocking(move || fs::copy(&copy_source, &copy_target))
        .await
        .map_err(|e| format!("Publish Quick Reel MP4: {e}"))?
        .map_err(|e| format!("Publish Quick Reel MP4: {e}"))?;
    let filesize = fs::metadata(&target)
        .map_err(|e| format!("Quick Reel MP4 metadata: {e}"))?
        .len();
    if filesize < 1024 {
        let _ = fs::remove_file(&target);
        return Err("Quick Reel MP4 is unexpectedly empty".into());
    }
    Ok(json!({
        "file":"quick_reel.mp4","size_bytes":filesize,
        "render_source":"original_recording","layout":layout,
        "quality_policy":receipt["quality_policy"],
        "camera_tracking_sha_verified":receipt["camera_tracking_sha_verified"],
        "mp4_quality":receipt["mp4_quality"],"montage_job_id":job_id,
        "native_original_clips_verified":true,
        "duration_sec":receipt["duration_sec"],
        "requested_duration_sec":receipt["requested_duration_sec"],
        "shortage_sec":receipt["shortage_sec"]
    }))
}

pub(super) async fn run_native_pipeline(
    original: &Arc<AppState>,
    run: &PreparedRun,
    mut videos: Vec<Value>,
    cancelled: watch::Receiver<bool>,
) -> Result<(Value, Vec<Value>), String> {
    if *cancelled.borrow() {
        return Err("cancelled".into());
    }
    // Workspace creation verifies prepared-cache SHA receipts and copies the
    // soundtrack; keep that blocking work off the tokio workers.
    let workspace_state = original.clone();
    let workspace_run = run.clone();
    let workspace =
        tokio::task::spawn_blocking(move || create_run_workspace(&workspace_state, &workspace_run))
            .await
            .map_err(|e| format!("Quick Reel workspace task: {e}"))?
            .map_err(reason)?;
    let count = workspace.aliases.len();
    let mut candidates = Vec::<RankedRally>::new();
    let mut trajectories = Vec::with_capacity(count);
    let _gpu_permit = original
        .inference_limit
        .acquire()
        .await
        .map_err(|e| format!("Cannot reserve Quick Reel CUDA device: {e}"))?;
    for (index, alias) in workspace.aliases.iter().enumerate() {
        if *cancelled.borrow() {
            return Err("cancelled".into());
        }
        verify_source(&run.sources[index]).map_err(reason)?;
        let start_pct = 15.0 + 70.0 * index as f64 / count as f64;
        stage_status(
            run,
            &videos,
            &format!("Разметка поля и сетки: {}/{}", index + 1, count),
            1,
            start_pct,
        )?;
        let calibration = crate::court_detection::automatic_calibration(
            workspace.app.clone(),
            &workspace.project_id,
            alias,
            run.plans[index].duration_sec,
            || *cancelled.borrow(),
        )
        .await?;
        videos[index]["court_calibration"] = calibration;
        let (analysis, evidence_sha, original_source) = quick_analysis(
            &workspace,
            run,
            &videos,
            index,
            &cancelled,
            start_pct + 5.0 / count as f64,
        )
        .await?;
        if *cancelled.borrow() {
            return Err("cancelled".into());
        }
        if videos[index]["court_calibration"]["court_revision"] != analysis.court_revision {
            return Err("Quick Reel court changed before Rally Detector completed".into());
        }
        let ball = analysis.ball_job_id;
        let intervals = analysis.intervals;
        trajectories.push(if run.layout == QuickReelLayout::VerticalFollow {
            analysis.points
        } else {
            Vec::new()
        });
        videos[index]["fresh_gpu_jobs"] = json!({"ball":ball});
        videos[index]["state"] = json!("Rally Detector");
        videos[index]["progress"] = json!(100.0);
        videos[index]["ball_rally_evidence"] = json!({
            "ball_job_id":ball,"ball_sha256":evidence_sha,
            "original_source":original_source,"rally_count":intervals.len(),
            "policy":"canonical_primary_rally_mask",
            "court_revision":analysis.court_revision,
            "rally_mask_sha256":analysis.rally_mask_sha256,
            "trajectory_sha256":analysis.trajectory_sha256
        });
        candidates.extend(intervals.into_iter().map(|(start, end)| RankedRally {
            video: alias.clone(),
            ball_job_id: ball.clone(),
            start,
            end,
        }));
        stage_status(
            run,
            &videos,
            "Rally Detector",
            3,
            15.0 + 70.0 * (index + 1) as f64 / count as f64,
        )?;
    }
    drop(_gpu_permit);
    let target_frames = (run.audio_duration * 30.0).round() as u64;
    let actually_selected = best_quick_rallies(candidates, target_frames);
    if actually_selected.is_empty() {
        return Err("Quick Reel: no reliable ball-motion rallies; no MP4 published".into());
    }
    let mut ordered = Vec::new();
    let mut camera_tracks = (run.layout == QuickReelLayout::VerticalFollow).then(Vec::new);
    let mut selected_frames = 0u64;
    for row in &actually_selected {
        let index = workspace
            .aliases
            .iter()
            .position(|alias| alias == &row.video)
            .ok_or("Unknown Quick Reel source")?;
        verify_source(&run.sources[index]).map_err(reason)?;
        if videos[index]["ball_rally_evidence"]["ball_job_id"] != row.ball_job_id {
            return Err("Quick Reel rally source mismatch".into());
        }
        selected_frames += row.end - row.start + 1;
        if let Some(tracks) = camera_tracks.as_mut() {
            tracks.push(camera_track_for_clip(
                &trajectories[index],
                row.start,
                row.end,
            )?);
        }
        ordered.push(SelectedClip {
            video: row.video.clone(),
            start_frame: row.start,
            end_frame: row.end,
            analysis_offset_sec: None,
        });
    }
    stage_status(run, &videos, "Montage", 4, 85.0)?;
    let mut outcome =
        quick_montage(&workspace, run, &videos, ordered, camera_tracks, &cancelled).await?;
    if *cancelled.borrow() {
        let _ = fs::remove_file(run.root.join("quick_reel.mp4"));
        return Err("cancelled".into());
    }
    let receipt = json!({
        "schema":"volley-native-quick-reel/5","id":run.id,"layout":run.layout,
        "source_type":"fresh_native_gpu_cpu",
        "reused_artifacts":["video_preparation_only"],
        "project_created":false,
        "source_selection":run.sources,
        "cpu_sources":videos,
        "highlight_policy":"longest_canonical_primary_rallies",
        "target_duration_sec":run.audio_duration,
        "selected_duration_sec":selected_frames as f64 / 30.0,
        "selected_rallies":actually_selected.iter().map(|r|json!({
            "ball_job_id":r.ball_job_id,"video":r.video,
            "start_frame":r.start,"end_frame":r.end
        })).collect::<Vec<_>>(),
        "output":outcome,
    });
    storage::write_json_atomic(&run.root.join("result.json"), &receipt).map_err(reason)?;
    let _ = fs::remove_dir_all(&workspace.app.data_root);
    outcome["fresh_gpu_cpu"] = json!(true);
    outcome["cached_inference_reused"] = json!(false);
    Ok((outcome, videos))
}
