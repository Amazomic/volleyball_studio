use super::*;

#[cfg(any(unix, windows))]
pub(super) fn shared_native_pose_supported(enabled: bool, width: u32, height: u32) -> bool {
    enabled
        && width >= 2
        && height >= 2
        && (width as u64)
            .saturating_mul(height as u64)
            .saturating_mul(3)
            <= volley_media::raw_decoder::MAX_NATIVE_RGB_FRAME_BYTES as u64
}

/// The existing fusion evidence uses disjoint 9-frame model windows.
#[cfg(any(unix, windows))]
pub(super) fn shared_primary_requested(
    flag: Option<&str>,
    stride: usize,
    pose_enabled: bool,
    pose_mode: crate::pose_inference::PoseInputMode,
) -> bool {
    // Shared NVDEC (+ verified software fallback) is the production default
    // for the normal nine-frame GPU pipeline. VOLLEY_SHARED_PRIMARY=0 is
    // an explicit rollback, preserving old standalone GPU artifacts.
    // Custom model-window strides and continuous video-pose requests still
    // use the established individual model path; never silently resample.
    matches!(flag, None | Some("1") | Some("true"))
        && stride == 9
        && (!pose_enabled || pose_mode == crate::pose_inference::PoseInputMode::Photo)
}

// GPU stage coordinates (progress window, status document, cancellation)
// stay explicit; a stage-context struct is planned for stage E.
#[expect(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) async fn gpu(
    app: &Arc<AppState>,
    request: &StartRequest,
    model: ModelKind,
    cancel: &AtomicBool,
    path: &Path,
    status: &mut Value,
    from: f64,
    share: f64,
) -> Result<String, String> {
    // Defense in depth: a CPU-post request must never reach native GPU model
    // startup, even if the caller's branching is later changed.
    if !request.mode.allows_gpu_execution() {
        return Err("CPU-постобработка не имеет права запускать GPU-модели".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let model_name = if model == ModelKind::Ball {
        "VballNet"
    } else {
        request.gpu.person_detector.label()
    };
    let total = status["gpu_total_frames"].as_u64().unwrap_or(0);
    progress_with_frames(
        path,
        status,
        &format!("GPU · {model_name}"),
        from,
        Some((0, total)),
    )?;
    log_event(
        path,
        &format!("GPU · {model_name}"),
        "info",
        "Подготовка вызова нативной модели",
    )?;
    let payload = json!({
        "project_id": request.project_id,
        "video": request.video,
        "model": model,
        "device": "cuda",
        "gpu_device_id": 0,
        "stride": request.gpu.stride,
        "person_stride": request.gpu.pose_stride,
        "person_detector": request.gpu.person_detector,
        "gpu_memory_limit_mb": request.gpu.gpu_memory_limit_mb,
        "cpu_threads": request.gpu.cpu_threads,
        "analysis_range":request.analysis_range
    });
    let config: inference_full::StartRequest = serde_json::from_value(payload.clone())
        .map_err(|e| format!("Неверный GPU-профиль: {e}"))?;
    log_native(
        path,
        &format!("GPU · {model_name}"),
        "inference_full::start",
        payload,
    )?;
    let Json(start) =
        inference_full::start_integrated(State(app.clone()), HeaderMap::new(), Json(config))
            .await
            .map_err(reason)?;
    let id = require_id(&start, "job_id")?;
    let mut last_phase = String::new();
    let mut last_bucket = -1i32;
    crate::gpu_poll::wait(
        app,
        &request.project_id,
        &id,
        || cancel.load(Ordering::Acquire),
        |gpu_status| {
            status["current_gpu_job_id"] = json!(id);
            let phase = gpu_status["phase"].as_str().unwrap_or("unknown");
            let pct = gpu_status["progress_percent"].as_f64().unwrap_or(0.0);
            let bucket = (pct.clamp(0.0, 100.0) / 10.0).floor() as i32;
            if phase != last_phase || bucket > last_bucket {
                log_event(
                    path,
                    &format!("GPU · {model_name}"),
                    "info",
                    &format!("job_id={id} · phase={phase} · прогресс={pct:.1}%"),
                )?;
                last_phase = phase.to_owned();
                last_bucket = bucket;
            }
            if phase == "complete" {
                status["current_gpu_job_id"] = Value::Null;
            }
            let done = gpu_status["decoded_frames"].as_u64().unwrap_or(0);
            let total = status["gpu_total_frames"].as_u64().unwrap_or(done).max(1);
            progress_with_frames(
                path,
                status,
                &format!("GPU · {model_name}: {phase}"),
                from + share * pct.clamp(0.0, 100.0) / 100.0,
                Some((done, total)),
            )
        },
    )
    .await
}

pub(super) async fn cpu<T: Send + 'static>(
    app: Arc<AppState>,
    request: T,
    handler: fn(&AppState, &T) -> Result<Value, ApiError>,
) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || handler(&app, &request))
        .await
        .map_err(|e| format!("CPU worker: {e}"))?
        .map_err(reason)
}
async fn begin_publication(turn: &mut VideoTurn, cancel: &AtomicBool) -> Result<(), String> {
    turn.wait_detector(cancel).await?;
    turn.finish_detector();
    turn.wait_publish(cancel).await
}

async fn rebuild_gpu_fusion(
    app: &Arc<AppState>,
    request: &StartRequest,
    path: &Path,
    status: &mut Value,
    ball: String,
    players: String,
) -> Result<Value, String> {
    progress(path, status, "Объединение · VBallNet и рамки игроков", 82.0)?;
    log_native(
        path,
        "Объединение GPU",
        "inference_fusion::do_fusion",
        json!({"project_id":request.project_id,"video":request.video,"vball_job_id":ball,"person_job_id":players}),
    )?;
    let fusion = cpu(
        app.clone(),
        inference_fusion::FuseRequest {
            project_id: request.project_id.clone(),
            video: request.video.clone(),
            vball_job_id: ball,
            person_job_id: players,
        },
        inference_fusion::do_fusion,
    )
    .await?;
    let fusion_id = require_id(&fusion, "fusion_id")?;
    status["analysis_id"] = json!(fusion_id);
    save(path, status)?;
    log_event(
        path,
        "Объединение GPU",
        "success",
        &format!("GPU объединён: fusion_id={fusion_id}"),
    )?;
    Ok(fusion)
}

pub(super) async fn pipeline(
    app: &Arc<AppState>,
    request: &StartRequest,
    cancel: &Arc<AtomicBool>,
    path: &Path,
    status: &mut Value,
    turn: &mut VideoTurn,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    #[cfg(any(unix, windows))]
    let mut pending_shared_pose: Option<crate::pose_inference::PendingPose>;
    let mut early_poses = None;
    let shared_reid_crops =
        crate::native_player_tracks::SharedReidCrops::new(request.post.reid_buffer_mib)?;
    let reid_capture = (request.mode == PipelineMode::Full
        && request.post.reid_buffer_mib != Some(0))
    .then(|| shared_reid_crops.clone());
    log_native(
        path,
        "Проверка исходного видео",
        "preparation::plan_for_analysis_async",
        json!({"project_id":request.project_id,"video":request.video}),
    )?;
    progress(path, status, "Проверка исходного видео", 0.0)?;
    let ready = preparation::plan_for_analysis_async(
        app.clone(),
        &request.project_id,
        &request.video,
        if request.mode == PipelineMode::Post {
            request.source_analysis_id.as_deref()
        } else {
            None
        },
    )
    .await
    .map_err(reason)?;
    let prepared = preparation::ready_path_async(&ready)
        .await?
        .ok_or("Источник видео недоступен")?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    log_event(
        path,
        "Проверка исходного видео",
        "success",
        if request.mode == PipelineMode::Post {
            "Источник сохранённого анализа проверен"
        } else {
            "Источник проверен; первичный анализ читает оригинал без промежуточного MP4"
        },
    )?;
    status["gpu_total_frames"] = json!((request
        .analysis_range
        .map_or(ready.duration_sec, |range| range.end_sec - range.start_sec)
        * 30.0)
        .round()
        .max(0.0) as u64);
    progress(path, status, "Проверка исходного видео", 8.0)?;
    let (bytes, mtime_ns) = crate::inference_stream::source_stamp(&prepared)?;
    let identity = json!({"bytes":bytes,"mtime_ns":mtime_ns});
    let original_source = volley_media::preparation::source_provenance(&ready.source)?;
    status["original_source"] = original_source.clone();
    status["source_identity"] = identity.clone();
    let court_revision = Some(
        crate::video_edits::require_court_revision(app, &request.project_id, &request.video)
            .map_err(reason)?,
    );
    if status["queued_court_revision"] != json!(court_revision) {
        return Err("Разметка видео изменилась после постановки в очередь".into());
    }
    if !status["queue_id"].is_null()
        && ({
            let (bytes, mtime_ns) = crate::inference_stream::source_stamp(&ready.source)?;
            status["queued_source_identity"] != json!({"bytes":bytes,"mtime_ns":mtime_ns})
        } || json!(crate::video_edits::analysis_range(
            app,
            &request.project_id,
            &request.video
        )
        .map_err(reason)?)
            != status["analysis_range"])
    {
        return Err(
            "Источник, отрезок или разметка видео изменились после постановки в очередь".into(),
        );
    }
    status["court_revision"] = json!(court_revision);
    let populate_spatial = |status: &mut Value,
                            rally_id: &str,
                            from: f64,
                            to: f64|
     -> Result<(), String> {
        status["spatial_reconstruction"] = json!({
            "state":"complete","model_policy":"independent_observations_v1","coordinates_state":"waiting"
        });
        progress(path, status, "Spatial Reconstruction", from)?;
        let result = tokio::task::block_in_place(|| {
            crate::native_preview_overlay::populate_spatial_model(
                app,
                (&request.project_id, &request.video, rally_id),
                cancel,
                |done, total| {
                    let fraction = done as f64 / total.max(1) as f64;
                    status["spatial_reconstruction"]["coordinates_state"] = json!("filling");
                    status["spatial_reconstruction"]["windows_processed"] = json!(done);
                    status["spatial_reconstruction"]["windows_total"] = json!(total);
                    if let Some(last) = status["stages"]
                        .as_array_mut()
                        .and_then(|rows| rows.last_mut())
                    {
                        last["progress_percent"] = json!(100.0 * fraction);
                    }
                    progress(
                        path,
                        status,
                        "Spatial Reconstruction",
                        from + (to - from) * fraction,
                    )
                },
            )
        });
        status["spatial_reconstruction"] = match result {
            Ok(summary) => summary,
            Err(error) => json!({"state":"failed","model_policy":"independent_observations_v1",
                "coordinates_state":"failed","error":error}),
        };
        save(path, status)?;
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        Ok(())
    };
    log_event(
        path,
        "Выбор версии",
        "info",
        "Проверка GPU/CPU профилей, подготовленного видео и подписанных идентификаторов источника",
    )?;
    let fresh = matches!(request.baseline, Some(AnalysisBaseline::Fresh))
        .then(|| reusable_versions(app, request, status));
    if request.mode.allows_gpu_execution() {
        tokio::task::block_in_place(|| {
            stage_files::record(&app.repository_root, &request.gpu, status)
        });
        save(path, status)?;
    }
    let reusable = fresh.unwrap_or_else(|| reusable_versions(app, request, status));
    if reusable.video {
        status["reused_stages"]["video"] = json!(true);
    }
    if request.mode == PipelineMode::Post {
        let source_id = request
            .source_analysis_id
            .as_deref()
            .ok_or("Не выбран первичный GPU-анализ в верхней панели")?;
        let mut source = selected_gpu(app, request, &identity, source_id)?;
        let current_range =
            crate::video_edits::analysis_range(app, &request.project_id, &request.video);
        status["reused_stages"]["video"] =
            json!(current_range
                .is_ok_and(|range| { same_preparation(&source, status, &json!(range)) }));
        let mut scope_source = source.clone();
        scope_source["original_source"] = original_source.clone();
        let (primary, primary_mask) =
            load_primary_rally_scope(app, &request.project_id, &scope_source)?;
        if primary_mask["ground_detector"]["court_revision"] != json!(court_revision) {
            return Err("Court calibration changed; run the first analysis phase again".into());
        }
        status["profile"]["post"]["ball_stabilizer"] =
            primary_mask["ball_stabilizer"]["settings"].clone();
        let (gpu, _) = decode_profiles(source["profile"]["gpu"].clone(), empty_profile())?;
        if gpu.pose_enabled || request.post.touches.require_pose {
            let project = projects::project_root(app).join(&request.project_id);
            let fusion = saved_stage(&project, "native_gpu_fusions", source_id, "frames.jsonl")
                .ok_or("Выбранный GPU-анализ не найден")?;
            if !cpu_retrack::has_refined_pose(
                &project,
                source_id,
                fusion["sha256"].as_str().ok_or("Нет SHA-256 Fusion")?,
                Some(&primary.sha256),
                court_revision.as_deref(),
            )? {
                return Err("Для пересчёта нужны позы RTMPose, измеренные по стабильным рамкам. Запустите анализ повторно.".into());
            }
        }
        status["gpu_rally_mask_sha256"] = json!(primary.sha256);
        status["analysis_id"] = source["analysis_id"].clone();
        status["analysis_range"] = source["analysis_range"].clone();
        status["gpu_jobs"] = source["gpu_jobs"].clone();
        copy_rally_touch_count(status, &source);
        status["shared_pose"] = source["shared_pose"].clone();
        status["rally_block_pipeline"] = source["rally_block_pipeline"].clone();
        status["pose_frame_progress"] = source["pose_frame_progress"].clone();
        status["profile"]["gpu"] = json!(gpu);
        tokio::task::block_in_place(|| stage_files::record(&app.repository_root, &gpu, status));
        stage_files::prepare_comparison(&mut source, status);
        stage_files::inherit_primary(status, &source);
        status["gpu_model_stack"] = source["gpu_model_stack"].clone();
        status["gpu_reused"] = json!(true);
        status["cached_stage_results"] = cached_stage_results(&source, false);
        status["reused_from_id"] = source["id"].clone();
        save(path, status)?;
        log_event(
            path,
            "CPU",
            "info",
            &format!("Создаётся новая CPU-версия для выбранного fusion_id={source_id}"),
        )?;
        progress(
            path,
            status,
            "Выбран сохранённый GPU-анализ · новый CPU-пересчёт",
            82.0,
        )?;
    } else if let Some(existing) = reusable.full {
        status["analysis_id"] = existing["analysis_id"].clone();
        status["gpu_jobs"] = existing["gpu_jobs"].clone();
        status["shared_pose"] = existing["shared_pose"].clone();
        status["pose_frame_progress"] = existing["pose_frame_progress"].clone();
        status["gpu_rally_mask"] = existing["gpu_rally_mask"].clone();
        copy_rally_touch_count(status, &existing);
        status["analysis_frames_processed"] = json!(pipeline_frames_processed(&existing));
        status["gpu_rally_mask_sha256"] = existing["gpu_rally_mask_sha256"].clone();
        status["touch_attribution_count"] = existing["touch_attribution_count"].clone();
        status["servers_assigned"] = existing["servers_assigned"].clone();
        status["serves_total"] = existing["serves_total"].clone();
        status["rally_score_count"] = existing["rally_score_count"].clone();
        status["cpu_runs"] = existing["cpu_runs"].clone();
        status["primary_tracking"] = existing["primary_tracking"].clone();
        status["player_tracking_stats"] = existing["player_tracking_stats"].clone();
        status["postprocessing_id"] = existing["postprocessing_id"].clone();
        status["rallies_published"] = existing["rallies_published"].clone();
        status["gpu_reused"] = json!(true);
        status["result_reused"] = json!(true);
        status["cached_stage_results"] = cached_stage_results(&existing, true);
        status["reused_from_id"] = existing["id"].clone();
        status["ball_stabilizer"] = existing["ball_stabilizer"].clone();
        status["ground_detector"] = existing["ground_detector"].clone();
        status["automatic_identity"] = existing["automatic_identity"].clone();
        status["automatic_identity_complete"] = existing["automatic_identity_complete"].clone();
        status["automatic_identity_error"] = existing["automatic_identity_error"].clone();
        log_event(
            path,
            "Повторное использование",
            "success",
            &format!(
                "Настройки совпали: GPU и CPU результатов повторно использованы из запуска {}",
                existing["id"].as_str().unwrap_or("?")
            ),
        )?;
        progress(
            path,
            status,
            "Настройки совпали: выбраны сохранённые версии GPU и CPU",
            99.9,
        )?;
        begin_publication(turn, cancel).await?;
        if request.mode != PipelineMode::Gpu {
            let rally_id = require_id(status, "postprocessing_id")?;
            populate_spatial(status, &rally_id, 99.9, 99.9)?;
        }
        return Ok(());
    }
    let mut cached_tracking = None;
    let mut crops = cpu_retrack::CachedCrops::default();
    let mut cached_touches = None;
    let mut cached_rallies = None;
    if request.mode.allows_gpu_execution() {
        if let Some(existing) = reusable.gpu {
            let hit = |stage: &str| stage_files::matches_stage(&existing, status, stage);
            let rebuild_fusion = !hit("fusion");
            (cached_tracking, cached_touches, cached_rallies) =
                cached_cpu(app, request, status, &existing);
            if cached_tracking.is_none() {
                crops = cached_crops(app, request, status, &existing);
            }
            status["analysis_id"] = existing["analysis_id"].clone();
            status["gpu_jobs"] = existing["gpu_jobs"].clone();
            status["gpu_rally_mask"] = existing["gpu_rally_mask"].clone();
            copy_rally_touch_count(status, &existing);
            status["analysis_frames_processed"] = json!(pipeline_frames_processed(&existing));
            status["gpu_rally_mask_sha256"] = existing["gpu_rally_mask_sha256"].clone();
            status["gpu_reused"] = json!(true);
            status["cached_stage_results"] = cached_stage_results(&existing, false);
            let metrics = cached_stage_results(&existing, true);
            for (hit, stages) in [
                (
                    cached_tracking.is_some() || crops.has_plan(),
                    &["boxes"][..],
                ),
                (cached_tracking.is_some() || crops.has_pose(), &["pose"][..]),
                (cached_tracking.is_some(), &["tracking"][..]),
                (cached_touches.is_some(), &["touches"][..]),
                (cached_rallies.is_some(), &["rally_score", "publish"][..]),
            ] {
                if hit {
                    for &stage in stages {
                        if !metrics[stage].is_null() {
                            status["cached_stage_results"][stage] = metrics[stage].clone();
                        }
                    }
                }
            }
            if cached_tracking.is_some() || crops.has_pose() {
                status["pose_frame_progress"] = existing["pose_frame_progress"].clone();
            }
            if cached_touches.is_some() {
                status["touch_attribution_count"] = existing["touch_attribution_count"].clone();
                status["servers_assigned"] = existing["servers_assigned"].clone();
                status["serves_total"] = existing["serves_total"].clone();
            }
            status["reused_from_id"] = existing["id"].clone();
            log_event(
                path,
                "Повторное использование GPU",
                "info",
                &format!(
                    "Сохранённые VBallNet, маска розыгрышей и детекции игроков выбраны из запуска {}",
                    existing["id"].as_str().unwrap_or("?")
                ),
            )?;
            progress(
                path,
                status,
                "Сохранённые детекции и розыгрыши найдены",
                82.0,
            )?;
            if rebuild_fusion {
                begin_publication(turn, cancel).await?;
                let ball = require_id(&status["gpu_jobs"], "ball")?;
                let players = require_id(&status["gpu_jobs"], "players")?;
                rebuild_gpu_fusion(app, request, path, status, ball, players).await?;
            }
        } else {
            log_event(
                path,
                "Первичный анализ",
                "info",
                &format!(
                    "Проверка сохранённых детекций мяча перед запуском {}",
                    request.gpu.person_detector.label()
                ),
            )?;
            // Primary shared GPU path has passed real-match evidence/CPU
            // parity; legacy independent inference remains a rollback.
            #[cfg(any(unix, windows))]
            let wants_shared = shared_primary_requested(
                std::env::var("VOLLEY_SHARED_PRIMARY").ok().as_deref(),
                request.gpu.stride,
                request.gpu.pose_enabled,
                request.gpu.pose_mode,
            );
            if !wants_shared {
                return Err("Для анализа игроков и поз нужен общий GPU-конвейер: шаг VBallNet 9, режим поз «Фото», VOLLEY_SHARED_PRIMARY не должен быть отключён".into());
            }
            #[cfg(any(unix, windows))]
            let shared_plan = if wants_shared {
                let plan = preparation::plan_for_analysis_async(
                    app.clone(),
                    &request.project_id,
                    &request.video,
                    None,
                )
                .await
                .map_err(reason)?;
                let source = preparation::ready_path_async(&plan)
                    .await?
                    .ok_or("Original video not ready for shared GPU analysis")?;
                if source != plan.source {
                    return Err("Shared GPU analysis requires the original video".into());
                }
                Some(plan)
            } else {
                None
            };
            #[cfg(any(unix, windows))]
            let shared = if let Some(plan) = shared_plan {
                log_native(
                    path,
                    "Общий GPU",
                    "inference_full::run_joint_pair",
                    json!({
                        "project_id":request.project_id,
                        "video":request.video,
                        "stride":request.gpu.stride,
                        "person_stride":request.gpu.pose_stride,
                        "mode":"shared_nvdec_primary_v1",
                        "pose_enabled":request.gpu.pose_enabled,
                        "primary_rallies":request.gpu.primary_rallies,
                    }),
                )?;
                let queued = !status["queue_id"].is_null();
                if queued {
                    progress(path, status, "Ожидание очереди VBallNet", 8.0)?;
                }
                turn.wait_detector(cancel).await?;
                let independent = turn.independent.clone();
                let permit = acquire_gpu(
                    independent
                        .as_ref()
                        .map_or(&app.inference_limit, |q| &q.joint),
                    cancel,
                )
                .await?;
                let rally_progress = Arc::new(std::sync::Mutex::new(
                    crate::rally_handoff::RallyStageProgress::default(),
                ));
                let block_mode = rally_pipeline_enabled(request);
                let ball_cache = cached_ball(app, request, status, reusable.ball.as_ref());
                let checking_ball = ball_cache.is_some();
                let result = tokio::task::block_in_place(|| {
                    inference_full::run_joint_pair(
                        app,
                        &request.project_id,
                        &request.video,
                        &plan.source,
                        ball_cache,
                        request
                            .analysis_range
                            .map_or(plan.duration_sec, |range| range.end_sec - range.start_sec),
                        request.analysis_range,
                        request.gpu.pose_stride,
                        false,
                        request.gpu.person_detector,
                        request.gpu.gpu_memory_limit_mb,
                        request.gpu.cpu_threads,
                        request.gpu.primary_rallies,
                        request.post.ball_stabilizer,
                        block_mode.then(|| cpu_retrack::EarlyPoseOptions {
                            independent: independent.clone(),
                            sampling: request.gpu.pose_sampling(),
                            tracking: request.post.tracking,
                            court: None,
                            interpolate_players: request.post.interpolate_players,
                            threads: request.gpu.cpu_threads,
                            cancelled: cancel.clone(),
                            progress: rally_progress.clone(),
                            checkpoint_root: path.parent().map(Path::to_path_buf),
                            reid_crops: reid_capture.clone(),
                        }),
                        cancel,
                        |fraction, processed, total, data| {
                            if block_mode && fraction >= 0.4 {
                                status["rally_stage_progress"] =
                                    crate::rally_handoff::update_progress(&rally_progress, |p| {
                                        serde_json::to_value(p)
                                    })?
                                    .map_err(|e| e.to_string())?;
                            }
                            match data {
                                Some(inference_full::JointProgressData::Timing(name, ms)) => {
                                    return log_event(
                                        path,
                                        "Подготовка анализа",
                                        "info",
                                        &format!("{name} — {ms} мс"),
                                    );
                                }
                                Some(inference_full::JointProgressData::RallyMask(
                                    mask,
                                    decoded_frames,
                                )) => {
                                    return publish_primary_rally_mask(
                                        path,
                                        status,
                                        mask,
                                        decoded_frames,
                                    );
                                }
                                Some(inference_full::JointProgressData::ReusedContacts {
                                    rallies,
                                }) => {
                                    status["reused_stages"]["touch_detector"] = json!(true);
                                    if rallies {
                                        for id in [
                                            "serve_detector",
                                            "net_detector",
                                            "sand_detector",
                                            "under_net_detector",
                                            "ball_hold_detector",
                                            "rallies",
                                        ] {
                                            status["reused_stages"][id] = json!(true);
                                        }
                                    }
                                    return save(path, status);
                                }
                                Some(inference_full::JointProgressData::BallFinished {
                                    reused,
                                    trajectory_reused,
                                }) => {
                                    if reused {
                                        status["reused_stages"]["ball"] = json!(true);
                                        log_event(
                                            path,
                                            "VBallNet",
                                            "success",
                                            "Проверены и загружены сохранённые детекции мяча",
                                        )?;
                                    }
                                    if independent.is_some() {
                                        turn.finish_detector();
                                    }
                                    if trajectory_reused {
                                        status["reused_stages"]["ball_stabilizer"] = json!(true);
                                        return save(path, status);
                                    }
                                }
                                Some(inference_full::JointProgressData::RallyStage(stage)) => {
                                    return progress_with_frames(
                                        path,
                                        status,
                                        stage,
                                        8.0 + 72.0 * fraction,
                                        None,
                                    );
                                }
                                Some(inference_full::JointProgressData::TouchCount(count)) => {
                                    set_rally_touch_count(status, count);
                                    return save(path, status);
                                }
                                None => {}
                            }
                            joint_progress(path, status, checking_ball, fraction, processed, total)
                        },
                    )
                })?;
                drop(permit);
                crate::preparation::primary_preview::enqueue(
                    app.clone(),
                    request.project_id.clone(),
                    request.video.clone(),
                    Some(result.source_provenance.clone()),
                );
                log_event(
                    path,
                    "Общий GPU",
                    "success",
                    &format!(
                        "GPU-проходов={}: {:?}, окон={}, кадров={}, zero_copy={}, fallback={}",
                        if result.ball_reused { 1 } else { 2 },
                        result.backend,
                        result.windows,
                        result.decoded_frames,
                        result.zero_copy,
                        result.fallback_reason.as_deref().unwrap_or("none")
                    ),
                )?;
                if result.ball_reused {
                    status["ball_reused"] = json!(true);
                    if let Some(source) = reusable
                        .ball
                        .as_ref()
                        .filter(|_| !result.ball_from_checkpoint)
                    {
                        status["ball_reused_from_job"] = source["gpu_jobs"]["ball"].clone();
                        let metrics = cached_stage_results(source, false);
                        if result.rallies_reused {
                            for id in [
                                "serve_detector",
                                "net_detector",
                                "sand_detector",
                                "under_net_detector",
                                "ball_hold_detector",
                                "rallies",
                            ] {
                                status["reused_stages"][id] = json!(true);
                                status["cached_stage_results"][id] = metrics[id].clone();
                            }
                        }
                        for (id, hit) in [
                            ("ball", true),
                            ("ball_stabilizer", result.trajectory_reused),
                            ("touch_detector", result.impacts_reused),
                        ] {
                            if hit {
                                status["reused_stages"][id] = json!(true);
                                status["cached_stage_results"][id] = metrics[id].clone();
                            }
                        }
                    }
                }
                status["phase1_checkpoint_key"] = json!(result.checkpoint_key);
                status["zero_copy_active"] = json!(result.zero_copy);
                status["gpu_rally_mask"] = result.rally_filter.unwrap_or(Value::Null);
                save(path, status)?;
                pending_shared_pose = result.pending_pose;
                early_poses = result.early_poses;
                status["early_pose_groups"] =
                    json!(early_poses.as_ref().map_or(0, |cache| cache.group_count()));
                if let Some(error) = result.early_pose_error {
                    log_event(
                        path,
                        "RTMPose",
                        "warning",
                        &format!("Rally pose prepass: {error}"),
                    )?;
                }
                save(path, status)?;
                Some((result.ball_job_id, result.player_job_id))
            } else {
                return Err(
                    "Общий GPU-конвейер не был выбран; отдельная детекция игроков запрещена".into(),
                );
            };
            let (ball, players) = shared.ok_or("Общий GPU-конвейер не вернул результаты")?;
            status["gpu_jobs"]["ball"] = json!(ball);
            status["gpu_jobs"]["players"] = json!(players);
            save(path, status)?;
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }

            if !status["queue_id"].is_null() {
                progress(path, status, "Ожидание очереди публикации", 80.0)?;
            }
            begin_publication(turn, cancel).await?;
            let fusion = rebuild_gpu_fusion(app, request, path, status, ball, players).await?;
            let fusion_id = require_id(&fusion, "fusion_id")?;
            #[cfg(any(unix, windows))]
            if let Some(pending) = pending_shared_pose.take() {
                if cancel.load(Ordering::Acquire) {
                    return Err("cancelled".into());
                }
                // Pose evidence is invisible to reuse until its detector
                // source and SHA-bound fusion are both immutable and verified.
                let pose = pending.publish(&fusion, cancel)?;
                status["gpu_jobs"]["pose"] = pose["pose_run_id"].clone();
                status["shared_pose"] = shared_pose_metrics(status, &pose);
                save(path, status)?;
                log_event(
                    path,
                    "GPU · RTMPose-M",
                    "success",
                    &format!(
                        "Поза из общего RGB-потока: samples={}, players={}, fusion={fusion_id}",
                        pose["sampled_frames"], pose["player_poses"]
                    ),
                )?;
            }
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
        }
    }

    begin_publication(turn, cancel).await?;
    let (primary, primary_mask) = load_primary_rally_scope(app, &request.project_id, status)?;
    if request.mode == PipelineMode::Post {
        for key in ["padding_before_ms", "padding_after_ms"] {
            status["profile"]["gpu"]["primary_rallies"][key] =
                json!(primary_mask[key].as_u64().unwrap_or(0));
        }
    }
    status["gpu_rally_mask"] = primary_mask;
    normalize_rally_touch_count(status);
    status["gpu_rally_mask_sha256"] = json!(primary.sha256);
    status["primary_rally_source"] =
        json!({"ball_job_id":primary.ball_job_id,"sha256":primary.sha256});
    save(path, status)?;
    let fusion_id = require_id(status, "analysis_id")?;
    if cached_tracking.is_none() {
        log_native(
            path,
            "Track ID",
            "cpu_retrack::process",
            json!({"project_id":request.project_id,"video":request.video,"fusion_id":fusion_id,"settings":request.post.tracking}),
        )?;
    }
    let pose_enabled = request.mode.allows_gpu_execution() && request.gpu.pose_enabled;
    let refine_pose =
        (pose_enabled && cached_tracking.is_none()).then_some(cpu_retrack::PoseRefinement {
            threads: request.gpu.cpu_threads,
            memory_mb: request.gpu.gpu_memory_limit_mb,
            ball_stabilizer: request.post.ball_stabilizer,
            sampling: request.gpu.pose_sampling(),
            early: early_poses,
            reid_crops: reid_capture,
            crops,
        });
    let pose_permit = if let Some(refinement) = refine_pose.as_ref().filter(|r| !r.crops.has_pose())
    {
        let plan =
            preparation::plan_for(app, &request.project_id, &request.video).map_err(reason)?;
        let native = volley_media::probe(&plan.source)?;
        if !shared_native_pose_supported(true, native.width, native.height) {
            return Err("RTMPose: исходное разрешение превышает предел декодера".into());
        }
        if refinement.early.is_none() {
            progress(path, status, "Ожидание очереди RTMPose", 86.0)?;
            Some(if let Some(queues) = &turn.independent {
                queues.reid(cancel).await?
            } else {
                acquire_gpu(&app.inference_limit, cancel).await?
            })
        } else {
            None
        }
    } else {
        None
    };
    if request.mode == PipelineMode::Post {
        progress(path, status, "CPU · Track ID", 86.0)?;
    } else if status["gpu_reused"] == true && cached_tracking.is_none() {
        progress(path, status, "CPU · Связывание рамок игроков", 86.0)?;
    }
    let replay_request = cpu_retrack::ReplayRequest {
        project_id: request.project_id.clone(),
        video: request.video.clone(),
        fusion_id,
        settings: Some(request.post.tracking),
        interpolate_pose: request.post.interpolate_pose,
        interpolate_players: request.post.interpolate_players,
    };
    let replay = if let Some(replay) = cached_tracking {
        log_event(
            path,
            "Track ID",
            "success",
            "Сохранённые треки использованы повторно",
        )?;
        replay
    } else {
        tokio::task::block_in_place(|| {
            cpu_retrack::process_with_cancel(app, &replay_request, cancel, refine_pose, |event| {
                tracking_progress(path, status, request.mode, event)
            })
        })
        .map_err(reason)?
    };
    drop(pose_permit);
    let replay_id = require_id(&replay, "replay_id")?;
    if replay["court_revision"] != status["court_revision"] {
        return Err("Court calibration changed during player tracking".into());
    }
    if replay["player_frame_scope_version"] != "primary_gpu_selected_intervals_v1"
        || replay["player_frame_scope_sha256"] != status["gpu_rally_mask_sha256"]
        || replay["player_frame_scope_ball_job_id"] != status["gpu_jobs"]["ball"]
    {
        return Err("Трекинг CPU вышел за границы проверенной GPU-маски розыгрышей".into());
    }
    let pose_ready = replay["pose_refinement_policy"] == cpu_retrack::POSE_REFINEMENT_POLICY;
    if (status["profile"]["gpu"]["pose_enabled"] == true
        || (request.mode != PipelineMode::Gpu && request.post.touches.require_pose))
        && !pose_ready
    {
        return Err(
            "Для выбранных настроек трекинга нет совместимых поз RTMPose. Запустите анализ повторно."
                .into(),
        );
    }
    status["primary_tracking"] = json!({
        "replay_id":replay_id,"pose_ready":pose_ready,"pose_sampling":replay["pose_sampling"],
    });
    if request.mode != PipelineMode::Gpu {
        status["cpu_runs"]["tracking"] = json!(replay_id);
    }
    if pose_ready {
        log_event(
            path,
            "RTMPose",
            "success",
            &format!(
                "Позы уточнены по RGB оригинала и стабилизированным рамкам: {}",
                replay["refined_pose_count"].as_u64().unwrap_or_default()
            ),
        )?;
    }
    status["player_tracking_stats"] = json!({
        "association": replay["player_association"],
        "raw_detections": replay["raw_player_detections"],
        "total_track_ids": replay["tentative_track_count"],
        "short_track_ids": replay["discarded_short_track_ids"],
        "track_ids": replay["provisional_track_count"],
        "refined_poses": replay["refined_pose_count"],
    });
    status["cpu_player_frame_coverage"] = json!({
        "processed_frames":replay["player_frames_processed"],
        "eligible_frames":replay["player_frame_scope_frames"],
        "total_frames":replay["frames"],
    });
    save(path, status)?;
    log_event(
        path,
        "Track ID",
        "success",
        &format!(
            "Трекинг завершён: replay_id={replay_id} · ID подтверждено={} ·              коротких ID отброшено={} · обнаружений отброшено={}",
            replay["provisional_track_count"].as_u64().unwrap_or(0),
            replay["discarded_short_track_ids"].as_u64().unwrap_or(0),
            replay["discarded_short_track_detections"].as_u64().unwrap_or(0),
        ),
    )?;
    log_event(
        path,
        "Track ID",
        "info",
        &format!(
            "CPU обработал {} из {} кадров выбранных игровых интервалов (всего кадров мяча: {})",
            replay["player_frames_processed"],
            replay["player_frame_scope_frames"],
            replay["frames"],
        ),
    )?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }

    if request.mode == PipelineMode::Gpu {
        return Ok(());
    }
    let replay_sha = replay["sha256"]
        .as_str()
        .ok_or("У треков отсутствует SHA-256")?;
    let stabilized = if cached_rallies.is_none() {
        Some(tokio::task::block_in_place(|| {
            cpu_touches::load_primary_replay(
                app,
                &request.project_id,
                &request.video,
                &replay_id,
                cancel,
            )
        })?)
    } else {
        None
    };
    let touches = if let Some(touches) = cached_touches {
        status["ball_stabilizer"] = touches["ball_stabilizer"].clone();
        status["ground_detector"] = touches["ground_detector"].clone();
        log_event(
            path,
            "Touch Attribution",
            "success",
            "Сохранённая атрибуция использована повторно",
        )?;
        touches
    } else {
        let stabilized = stabilized
            .as_ref()
            .ok_or("Missing primary ball trajectory")?;
        status["ball_stabilizer"] = stabilized.summary();
        save(path, status)?;
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let touch_request = cpu_touches::TouchRequest {
            project_id: request.project_id.clone(),
            video: request.video.clone(),
            replay_id: replay_id.clone(),
            settings: Some(request.post.touches),
            pose_classification: request.post.pose_classification,
        };
        status["touch_attribution_count"] = json!(0);
        status["servers_assigned"] = json!(0);
        status["serves_total"] = json!(primary.intervals.len());
        progress(path, status, "Touch Attribution", 91.0)?;
        let ground = tokio::task::block_in_place(|| {
            cpu_touches::ground_stage::prepare_touch_detection(
                app,
                &touch_request,
                stabilized,
                &primary,
                cancel,
            )
        })?;
        if ground.summary["court_revision"] != status["court_revision"] {
            return Err("Court calibration changed during Ground Detector".into());
        }
        status["ground_detector"] = ground.summary.clone();
        if status["touch_detector_count"].is_null() {
            let count = cpu_touches::confirmed_rally_touch_count(
                &status["gpu_rally_mask"],
                ground.breaks.iter().map(|impact| impact.frame),
            )?;
            set_rally_touch_count(status, count);
        }
        save(path, status)?;
        log_event(
            path,
            "Touch Attribution",
            "success",
            &format!(
                "Изломы траектории: {}; кандидаты пола в розыгрышах: {}",
                ground.breaks.len(),
                ground.summary["scoped_candidate_count"]
            ),
        )?;
        progress(path, status, "Touch Attribution", 91.5)?;
        log_native(
            path,
            "Touch Attribution",
            "cpu_touches::attribute_primary_with_progress_cancel",
            json!({"project_id":request.project_id,"video":request.video,"replay_id":replay_id,"settings":request.post.touches,"primary_ball_job_id":primary.ball_job_id}),
        )?;
        tokio::task::block_in_place(|| {
            cpu_touches::attribute_primary_with_progress_cancel(
                app,
                &touch_request,
                request.post.rallies,
                &primary,
                stabilized,
                &ground,
                &mut |done, total, classified, assigned| {
                    status["servers_assigned"] = json!(assigned);
                    status["touch_attribution_count"] = json!(classified);
                    progress_with_frames(
                        path,
                        status,
                        "Touch Attribution",
                        91.5 + 3.5 * done as f64 / total.max(1) as f64,
                        Some((done, total)),
                    )
                },
                cancel,
            )
        })
        .map_err(reason)?
    };
    let touch_id = require_id(&touches, "touch_id")?;
    if touches["court_revision"] != status["court_revision"] {
        return Err("Court calibration changed during CPU processing".into());
    }
    status["cpu_runs"]["touches"] = json!(touch_id);
    status["servers_assigned"] = touches["servers_assigned"].clone();
    status["serves_total"] = touches["initial_serve_proposal_count"].clone();
    save(path, status)?;
    log_event(
        path,
        "Touch Attribution",
        "success",
        &format!("Track ID и типы касаний сохранены: touch_id={touch_id}"),
    )?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }

    let rallies = if let Some(rallies) = cached_rallies {
        status["rally_score_count"] = rallies["rally_score_count"].clone();
        log_event(
            path,
            "Rally Score",
            "success",
            "Сохранённые очки и розыгрыши использованы повторно",
        )?;
        rallies
    } else {
        let stabilized = stabilized
            .as_ref()
            .ok_or("Missing primary ball trajectory")?;
        progress(path, status, "Rally Score", 95.0)?;
        log_native(
            path,
            "Rally Score",
            "cpu_rallies::score_then_publish_primary",
            json!({"project_id":request.project_id,"video":request.video,"primary_ball_job_id":primary.ball_job_id,"touch_id":touch_id}),
        )?;
        tokio::task::block_in_place(|| {
            cpu_rallies::score_then_publish_primary(
                app,
                &cpu_rallies::RallyRequest {
                    project_id: request.project_id.clone(),
                    video: request.video.clone(),
                    replay_id: replay_id.clone(),
                    touch_id,
                    settings: Some(request.post.rallies),
                },
                cancel,
                stabilized,
                &mut |count| {
                    status["rally_score_count"] = json!(count);
                    log_event(
                        path,
                        "Rally Score",
                        "success",
                        &format!("Определено очков: {count}"),
                    )?;
                    progress(path, status, "Публикация розыгрышей", 97.0)
                },
            )
        })
        .map_err(reason)?
    };
    let rally_id = require_id(&rallies, "rally_run_id")?;
    status["cpu_runs"]["rallies"] = json!(rally_id);
    status["postprocessing_id"] = json!(rally_id);
    status["rallies_published"] = rallies["rally_candidates"].clone();
    save(path, status)?;
    log_event(
        path,
        "Первичные розыгрыши",
        "success",
        &format!("Розыгрыши VBallNet доступны в предпросмотре: rally_run_id={rally_id}"),
    )?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let reid_permit = if !status["queue_id"].is_null()
        && request.post.reid_device != volley_inference::reid_openvino::ReidDevice::Cpu
    {
        progress(path, status, "Ожидание очереди ReID", 97.0)?;
        Some(if let Some(queues) = &turn.independent {
            queues.reid(cancel).await?
        } else {
            acquire_gpu(&app.inference_limit, cancel).await?
        })
    } else {
        None
    };
    progress(
        path,
        status,
        "Постобработка · автоматическая привязка игроков",
        97.0,
    )?;
    let refresh_id = Uuid::new_v4().simple().to_string();
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-volley-refresh-id",
        refresh_id.parse().map_err(|_| "Invalid ReID progress ID")?,
    );
    let reid_request = crate::native_player_tracks::ReidReviewRequest {
        project_id: request.project_id.clone(),
        video: request.video.clone(),
        replay_id: replay_id.clone(),
        expected_source_sha256: replay_sha.to_owned(),
        rally_run_id: Some(rally_id.clone()),
        primary_scope: None,
        action: "postprocess_auto_assign".into(),
        track_ids: Vec::new(),
        expected_revision: None,
        threshold_percent: 30,
        auto_threshold_percent: Some(request.post.auto_assign_threshold_percent),
        reid_device: request.post.reid_device,
    };
    let comparison = {
        let identity = crate::native_player_tracks::compare_primary_reid(
            app.clone(),
            headers,
            reid_request.clone(),
            &shared_reid_crops,
        );
        tokio::pin!(identity);
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(500));
        loop {
            tokio::select! {
                result = &mut identity => break result,
                _ = tick.tick() => {
                    if let Some(snapshot) = crate::native_player_tracks::refresh_progress_snapshot(&refresh_id) {
                        if record_reid_progress(status, snapshot, epoch_ms()) {
                            save(path, status)?;
                        }
                    }
                }
            }
        }
    };
    drop(reid_permit);
    record_reid_progress(
        status,
        json!({"stage":if comparison.is_ok() {"complete"} else {"failed"}}),
        epoch_ms(),
    );
    status["reid_shared_crops"] = shared_reid_crops.stats();
    drop(shared_reid_crops);
    save(path, status)?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let identity_result = comparison.and_then(|comparison| {
        tokio::task::block_in_place(|| {
            crate::native_player_tracks::commit_primary_reid(app, reid_request, &comparison)
        })
    });
    let identities = match identity_result {
        Ok(value) => value,
        Err(error) => {
            // Missing references or ReID runtime must not invalidate saved
            // tracking, touches and rallies. Expose the failure in the log.
            let message = reason(error);
            status["automatic_identity_complete"] = json!(false);
            status["automatic_identity_error"] = json!(message);
            save(path, status)?;
            log_event(
                path,
                "Игроки",
                "warning",
                &format!("Автопривязка не выполнена: {message}"),
            )?;
            return populate_spatial(status, &rally_id, 97.0, 99.0);
        }
    };
    status["automatic_identity"] = identities.clone();
    status["automatic_identity"]["decision_policy"] = json!("track_photo_consensus_v1");
    let remaining = identities["unassigned_track_ids"]
        .as_array()
        .ok_or("Некорректный результат привязки")?;
    status["automatic_identity_complete"] = json!(remaining.is_empty());
    save(path, status)?;
    if !remaining.is_empty() {
        let reason_count = |key: &str| {
            identities["unassigned_reasons"][key]
                .as_array()
                .map_or(0, Vec::len)
        };
        log_event(
            path,
            "Игроки",
            "warning",
            &format!(
                "Автопривязка: назначено {} ID, непривязанных {} ID (первые 12: {:?}). Порог {}%. Причины: нет совпадений {}, мало наблюдений {}, ниже порога {}, конфликт одновременной видимости {}, недопустимое совпадение {}, привязка не применена {}, запрещено вручную {}.",
                identities["automatic_count"],remaining.len(),
                remaining.iter().take(12).collect::<Vec<_>>(),
                request.post.auto_assign_threshold_percent,
                reason_count("no_photo_match"),
                reason_count("insufficient_observations"),
                reason_count("below_similarity_threshold"),
                reason_count("co_visible_identity_conflict"),
                reason_count("invalid_photo_match"),
                reason_count("assignment_not_applied"),
                reason_count("manually_suppressed")
            ),
        )?;
    } else {
        log_event(
            path,
            "Игроки",
            "success",
            &format!(
                "Предварительно привязано ID: {}",
                identities["automatic_count"]
            ),
        )?;
    }
    populate_spatial(status, &rally_id, 97.0, 99.0)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CompletionQuality {
    Complete,
    IdentityFailed,
    IdentityReviewRequired,
}

pub(super) fn completion_quality(mode: PipelineMode, status: &Value) -> CompletionQuality {
    if mode == PipelineMode::Gpu {
        return CompletionQuality::Complete;
    }
    if status["automatic_identity_error"]
        .as_str()
        .is_some_and(|error| !error.is_empty())
    {
        CompletionQuality::IdentityFailed
    } else if status["automatic_identity_complete"] == false {
        CompletionQuality::IdentityReviewRequired
    } else {
        CompletionQuality::Complete
    }
}

pub(super) fn cancelled_outcome(
    outcome: Result<(), String>,
    cancelled: bool,
) -> Result<(), String> {
    if cancelled {
        Err("cancelled".into())
    } else {
        outcome
    }
}

pub(super) async fn perform(
    state: Arc<AppState>,
    job: QueuedRun,
    cancel: Arc<AtomicBool>,
    mut turn: VideoTurn,
) {
    let QueuedRun {
        request,
        path,
        mut status,
        ..
    } = job;
    let _ = log_event(
        &path,
        request.mode.label(),
        "info",
        "Запуск создан, настройки и выбранный источник сохранены.",
    );
    let mut outcome = pipeline(&state, &request, &cancel, &path, &mut status, &mut turn).await;
    if outcome.is_ok() && request.mode != PipelineMode::Gpu && !cancel.load(Ordering::Acquire) {
        let _ = progress(&path, &mut status, "Монтажная временная разметка", 99.5);
        let rally = status["postprocessing_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let app = state.clone();
        let project = request.project_id.clone();
        match tokio::task::spawn_blocking(move || {
            crate::montage_material::publish_material(&app, &project, &rally)
        })
        .await
        {
            Ok(Ok(material)) => {
                status["montage_material"] = material;
                if let Err(error) = log_event(
                    &path,
                    "Монтажная разметка",
                    "success",
                    "Финальная временная разметка и план монтажа сохранены",
                ) {
                    outcome = Err(error);
                }
            }
            Ok(Err(error)) => outcome = Err(reason(error)),
            Err(error) => outcome = Err(format!("Timeline worker: {error}")),
        }
    }
    let _slot = manager().lock().await;
    outcome = cancelled_outcome(outcome, cancel.load(Ordering::Acquire));
    match outcome {
        Ok(()) => {
            status["status"] = json!("complete");
            let quality = completion_quality(request.mode, &status);
            status["completion_quality"] = json!(quality);
            status["stage"] = json!(if quality == CompletionQuality::IdentityFailed {
                "Анализ завершён · автопривязка игроков не выполнена"
            } else if quality == CompletionQuality::IdentityReviewRequired {
                "Анализ завершён · остались непривязанные ID"
            } else {
                match request.mode {
                    PipelineMode::Full => "GPU и CPU завершены",
                    PipelineMode::Gpu => "Первичный GPU-анализ завершён",
                    PipelineMode::Post => "Новая CPU-постобработка завершена",
                }
            });
            status["progress_percent"] = json!(100.0);
            status["pipeline_complete"] = json!(request.mode != PipelineMode::Gpu);
            let _ = log_event(
                &path,
                request.mode.label(),
                "success",
                if status["result_reused"] == true {
                    "Готовый GPU+CPU результат повторно использован"
                } else {
                    match request.mode {
                        PipelineMode::Full => "Все стадии полного анализа успешно завершены",
                        PipelineMode::Gpu => {
                            "Первичный анализ, стабильные рамки и выбранные позы сохранены"
                        }
                        PipelineMode::Post => "Новая CPU-версия сохранена без запуска GPU",
                    }
                },
            );
        }
        Err(error) => {
            let cancelled = error == "cancelled" || cancel.load(Ordering::Acquire);
            status["status"] = json!(if cancelled { "cancelled" } else { "failed" });
            status["stage"] = json!(if cancelled {
                "Обработка отменена"
            } else {
                "Ошибка анализа"
            });
            status["error"] = if cancelled { Value::Null } else { json!(error) };
            status["pipeline_complete"] = json!(false);
            let _ = log_event(
                &path,
                request.mode.label(),
                if cancelled { "warn" } else { "error" },
                if cancelled {
                    "Анализ отменён пользователем"
                } else {
                    &error
                },
            );
        }
    }
    status["current_gpu_job_id"] = Value::Null;
    finish_timed_stage(&mut status);
    let saved = save(&path, &status).is_ok();
    if saved && status["status"] == "complete" {
        turn.finish_publish();
        if let (Some(key), Some(root)) = (
            status["phase1_checkpoint_key"].as_str(),
            path.parent().and_then(Path::parent),
        ) {
            if key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
                let folder = root.join("phase1_checkpoints").join(key);
                if storage::safe_folder(&folder).is_ok() {
                    let _ = fs::remove_dir_all(folder);
                }
            }
        }
    }
}

fn record_pipeline_worker_failure(
    path: &Path,
    project_id: &str,
    id: &str,
    error: &str,
) -> Result<(), String> {
    let mut status = read(path).map_err(|e| format!("Чтение аварийного статуса анализа: {e:?}"))?;
    if status["schema"] != SCHEMA || status["project_id"] != project_id || status["id"] != id {
        return Err("Аварийный статус принадлежит другому анализу".into());
    }
    if ["complete", "failed", "cancelled"].contains(&status["status"].as_str().unwrap_or("")) {
        return Ok(());
    }
    let failed_stage = status["stage"].as_str().unwrap_or("Анализ").to_owned();
    status["status"] = json!("failed");
    status["stage"] = json!("Ошибка анализа");
    status["failed_stage"] = json!(failed_stage);
    status["error"] = json!(error);
    status["pipeline_complete"] = json!(false);
    status["current_gpu_job_id"] = Value::Null;
    finish_timed_stage(&mut status);
    save(path, &status)?;
    log_event(path, &failed_stage, "error", error)
}

pub(super) async fn supervise_pipeline_worker(
    worker: tokio::task::JoinHandle<()>,
    active: &Mutex<Option<Running>>,
    path: &Path,
    project_id: &str,
    id: &str,
    retain_slot: bool,
) {
    let Err(join_error) = worker.await else {
        return;
    };
    let message = if join_error.is_panic() {
        let panic = join_error.into_panic();
        let detail = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("неизвестная ошибка");
        format!("Аварийное завершение обработчика анализа: {detail}")
    } else {
        format!("Фоновая задача анализа неожиданно прервана: {join_error}")
    };
    let mut slot = active.lock().await;
    if !slot
        .as_ref()
        .is_some_and(|run| run.contains_run(project_id, id))
    {
        return;
    }
    if let Err(error) = record_pipeline_worker_failure(path, project_id, id, &message) {
        eprintln!("Pipeline worker {id} failed: {message}; status write: {error}");
    }
    if !retain_slot {
        *slot = None;
    }
}

pub(super) fn reusable_versions(
    app: &AppState,
    request: &StartRequest,
    status: &Value,
) -> ExistingVersions {
    let identity = &status["source_identity"];
    let current_id = status["id"].as_str().unwrap_or_default();
    let project = projects::project_root(app).join(&request.project_id);
    if request.mode.allows_gpu_execution() {
        let reusable = find_reusable(
            app,
            request,
            identity,
            current_id,
            rally_pipeline_enabled(request),
            status,
        );
        let matches = |saved: &Value| {
            saved["original_source"] == status["original_source"]
                && load_primary_rally_scope(app, &request.project_id, saved).is_ok_and(
                    |(_, mask)| mask == saved["gpu_rally_mask"] && primary_mask_current(&mask),
                )
        };
        ExistingVersions {
            video: reusable.video,
            ball: reusable.ball,
            full: reusable.full.filter(|saved| matches(saved)).filter(|v| {
                request.mode == PipelineMode::Full
                    && v["touch_detector_count"].as_u64().is_some()
                    && (v["primary_tracking"]["pose_ready"] != true
                        || v["pose_frame_progress"]["basis"] == "stable_crop_frames_v1")
                    && v["automatic_identity"]["decision_policy"] == "track_photo_consensus_v1"
                    && reusable_tracking(&project, request, v).is_some()
                    && v["analysis_id"].as_str().is_some_and(|fusion| {
                        v["cpu_runs"]["touches"]
                            .as_str()
                            .and_then(|id| {
                                saved_stage(
                                    &project,
                                    "native_cpu_touch_runs",
                                    id,
                                    "touch_candidates.jsonl",
                                )
                            })
                            .is_some_and(|touches| {
                                touch_inputs_current(app, &project, request, fusion, &touches)
                            })
                    })
                    && v["cpu_runs"]["tracking"]
                        .as_str()
                        .and_then(|replay| {
                            crate::native_player_tracks::automatic_links_revision(
                                app,
                                &request.project_id,
                                &request.video,
                                replay,
                            )
                            .ok()
                            .flatten()
                        })
                        .is_some_and(|current| {
                            v["automatic_identity"]["identity_revision"] == current
                        })
            }),
            gpu: reusable.gpu.filter(|saved| matches(saved)),
        }
    } else {
        ExistingVersions::default()
    }
}

pub(super) fn cached_cpu(
    app: &AppState,
    request: &StartRequest,
    status: &Value,
    existing: &Value,
) -> (Option<Value>, Option<Value>, Option<Value>) {
    let project = projects::project_root(app).join(&request.project_id);
    let hit = |stage| stage_files::matches_stage(existing, status, stage);
    let mut cached_touches = None;
    let mut cached_rallies = None;
    let cached_tracking =
        reusable_tracking(&project, request, existing).filter(|_| hit("tracking"));
    if request.mode == PipelineMode::Full {
        if let Some(track) = &cached_tracking {
            cached_touches = reusable_touches(&project, request, existing, track)
                .filter(|_| hit("touches"))
                .filter(|touches| {
                    existing["analysis_id"].as_str().is_some_and(|fusion| {
                        touch_inputs_current(app, &project, request, fusion, touches)
                    })
                });
            if let Some(touches) = &cached_touches {
                cached_rallies = reusable_rallies(&project, request, existing, track, touches)
                    .filter(|_| hit("publish"));
            }
        }
    }

    (cached_tracking, cached_touches, cached_rallies)
}

pub(super) fn cached_ball<'a>(
    app: &AppState,
    request: &StartRequest,
    status: &Value,
    source: Option<&'a Value>,
) -> Option<inference_full::BallCache<'a>> {
    let block_mode = rally_pipeline_enabled(request);
    source.and_then(|source| {
        let hit = |stage| stage_files::matches_stage(source, status, stage);
        Some(inference_full::BallCache {
            job: source["gpu_jobs"]["ball"].as_str()?,
            mask_sha: source["gpu_rally_mask_sha256"]
                .as_str()
                .filter(|_| hit("ball_stabilizer")),
            touches: hit("touch_detector"),
            rallies: if hit("rallies")
                && source["rally_block_pipeline"].as_bool().unwrap_or(false) == block_mode
                && source["profile"]["gpu"]["primary_rallies"] == json!(request.gpu.primary_rallies)
                && source["court_revision"] == status["court_revision"]
            {
                load_primary_rally_scope(app, &request.project_id, source)
                    .ok()
                    .map(|(_, m)| m)
                    .filter(primary_mask_current)
            } else {
                None
            },
        })
    })
}
