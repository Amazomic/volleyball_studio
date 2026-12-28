use super::*;

pub async fn start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> ApiResult<Value> {
    start_batch(state, headers, request, false).await
}

pub async fn start_project(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> ApiResult<Value> {
    start_batch(state, headers, request, true).await
}

pub(super) fn validate_start_profile(request: &StartRequest) -> Result<(), ApiError> {
    if request.mode == PipelineMode::Full
        && request.post.touches.require_pose
        && !request.gpu.pose_enabled
    {
        return Err(storage::bad_request(
            "Для алгоритма касаний по движению точек тела включите GPU-анализ позы",
        ));
    }
    if request
        .client_request_id
        .as_deref()
        .is_some_and(|id| !valid_id(id))
    {
        return Err(storage::bad_request("Некорректный идентификатор запроса"));
    }
    if !(1..=9).contains(&request.gpu.stride)
        || request.gpu.cpu_threads > 128
        || request.gpu.gpu_memory_limit_mb > 131072
        || !(1..=30).contains(&request.gpu.pose_stride)
        || !(1..=30).contains(&request.gpu.touch_pose_stride)
        || !(1..=30).contains(&request.gpu.background_pose_stride)
    {
        return Err(storage::bad_request(
            "GPU-профиль вне допустимых диапазонов",
        ));
    }
    if request.mode.allows_gpu_execution()
        && request.gpu.pose_mode != crate::pose_inference::PoseInputMode::Photo
    {
        return Err(storage::bad_request(
            "Рамки игроков и RTMPose должны использовать общий шаг кадров",
        ));
    }
    request
        .post
        .tracking
        .validate()
        .map_err(storage::bad_request)?;
    request
        .post
        .touches
        .validate()
        .map_err(storage::bad_request)?;
    request
        .post
        .rallies
        .validate()
        .map_err(storage::bad_request)?;
    Ok(())
}

async fn start_batch(
    state: Arc<AppState>,
    headers: HeaderMap,
    mut request: StartRequest,
    all_videos: bool,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if all_videos && request.mode != PipelineMode::Full && request.mode != PipelineMode::Post {
        return Err(storage::bad_request(
            "Очередь проекта требует полного анализа или второй фазы",
        ));
    }
    if (all_videos && request.mode == PipelineMode::Post)
        != request.source_launch_id.as_deref().is_some_and(valid_id)
        || (request.source_launch_id.is_some()
            && !(all_videos && request.mode == PipelineMode::Post))
    {
        return Err(storage::bad_request(
            "Выберите сохранённую первую фазу проекта",
        ));
    }
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Запуск анализа возможен только в рабочем хранилище",
        ));
    }

    storage::project_id(&request.project_id)?;
    storage::video_name(&request.video)?;
    if request.mode.allows_gpu_execution()
        && projects::canonical_source(&state, &request.video).is_ok()
    {
        request.analysis_range =
            crate::video_edits::analysis_range(&state, &request.project_id, &request.video)?;
    }
    if request.mode == PipelineMode::Post
        && request
            .source_analysis_id
            .as_deref()
            .is_none_or(|id| !valid_id(id))
    {
        return Err(storage::bad_request(
            "Для CPU-постобработки выберите GPU-анализ в шапке",
        ));
    }
    if request.mode != PipelineMode::Post && request.source_analysis_id.is_some() {
        return Err(storage::bad_request(
            "GPU-источник указывается только при CPU-пересчёте",
        ));
    }
    if let Some(base) = &request.baseline {
        let valid = match base {
            AnalysisBaseline::Fresh => true,
            AnalysisBaseline::Launch(id)
            | AnalysisBaseline::Run(id)
            | AnalysisBaseline::Fusion(id)
            | AnalysisBaseline::Gpu(id) => valid_id(id),
        };
        if !valid || request.mode != PipelineMode::Full {
            return Err(storage::bad_request("Некорректный исходный анализ"));
        }
    }
    validate_start_profile(&request)?;
    let project = projects::existing_project(&state, &request.project_id)?;
    if !project["videos"].as_array().is_some_and(|videos| {
        videos
            .iter()
            .any(|video| video.as_str() == Some(&request.video))
    }) {
        return Err(storage::bad_request(
            "Видео не принадлежит выбранному проекту",
        ));
    }
    let videos = if all_videos {
        queue_video_order(&project, &request.video)?
    } else {
        vec![request.video.clone()]
    };
    validate_queue_profiles(&request, &videos, all_videos)?;
    let queue_profiles_sha256 = request.queue_profiles_digest();
    let _admission = admission_guard().await;
    let mut slot = manager().lock().await;
    // If the HTTP response was lost after scheduling, replaying the same
    // client token must recover the saved run rather than launch a duplicate.
    if let Some(token) = request.client_request_id.as_deref() {
        let existing_root = folder(&state, &request.project_id, false)?;
        let latest_path = existing_root.join("latest.json");
        if latest_path.exists() {
            let latest = read(&latest_path)?;
            if let Some(previous_id) = latest["id"].as_str().filter(|id| valid_id(id)) {
                let previous = read(&status_path(&existing_root, previous_id)?)?;
                if previous["client_request_id"] == token {
                    if previous["schema"] != SCHEMA
                        || previous["project_id"] != request.project_id
                        || (if all_videos {
                            previous["queue_start_video"] != request.video
                        } else {
                            previous["video"] != request.video || !previous["queue_id"].is_null()
                        })
                        || previous["queue_profiles_sha256"] != json!(queue_profiles_sha256)
                        || previous["baseline"] != json!(request.baseline)
                        || previous["mode"] != json!(request.mode)
                        || previous["source_analysis_id"] != json!(request.source_analysis_id)
                        || previous["source_launch_id"] != json!(request.source_launch_id)
                        || !decode_profiles(
                            previous["profile"]["gpu"].clone(),
                            previous["profile"]["post"].clone(),
                        )
                        .is_ok_and(|(gpu, post)| {
                            json!(gpu) == json!(request.gpu) && json!(post) == json!(request.post)
                        })
                    {
                        return Err(storage::conflict("Идентификатор запроса уже использован"));
                    }
                    return Ok(Json(json!({"schema":SCHEMA,"id":previous_id,
                        "status":previous["status"],"queue_id":previous["queue_id"],"recovered":true})));
                }
            }
        }
    }
    if slot.is_some() {
        return Err(storage::conflict("Другой запуск анализа уже выполняется"));
    }
    if request.mode != PipelineMode::Post
        && (state.full_inference.has_active().await || state.quick_reel.has_active().await)
    {
        return Err(storage::conflict(
            "GPU занят отдельным запуском или быстрым рилсом",
        ));
    }
    let scoped_state = project_guard::analysis_scope(&state, &request.project_id)?;
    let project_id = request.project_id.clone();
    let start_video = request.video.clone();
    if all_videos
        && queue_video_order(
            &projects::existing_project(&state, &project_id)?,
            &start_video,
        )? != videos
    {
        return Err(storage::conflict(
            "Список видео изменился после выбора профилей",
        ));
    }
    let court_revisions = videos
        .iter()
        .map(|video| crate::video_edits::require_court_revision(&state, &project_id, video))
        .collect::<Result<Vec<_>, _>>()?;
    let root = folder(&state, &project_id, true)?;
    let changed = stage_files::project_changes(&root, &request)?;
    let ids: Vec<String> = videos
        .iter()
        .map(|_| Uuid::new_v4().simple().to_string())
        .collect();
    let id = ids[0].clone();
    let queue_id = all_videos.then_some(id.clone());
    let sources = match request.source_launch_id.as_deref() {
        Some(launch) => post_queue_sources(&root, &project_id, launch, &videos, &request)?,
        None => BTreeMap::new(),
    };
    let mut jobs = Vec::with_capacity(videos.len());
    for (index, (video, run_id)) in videos.into_iter().zip(ids.iter()).enumerate() {
        let mut scoped = request.scoped_to_video(&video);
        if let Some(source) = sources.get(&video) {
            scoped.source_analysis_id = Some(source.clone());
        }
        let mut queue_snapshot = json!({"court":court_revisions[index]});
        if all_videos {
            storage::video_name(&scoped.video)?;
            let source = projects::canonical_source(&state, &scoped.video)?;
            scoped.analysis_range =
                crate::video_edits::analysis_range(&state, &project_id, &scoped.video)?;
            let duration = match scoped.analysis_range {
                Some(range) => range.end_sec - range.start_sec,
                None => {
                    volley_media::probe(&source)
                        .map_err(storage::bad_request)?
                        .duration_sec
                }
            };
            if !duration.is_finite() || duration <= 0.0 {
                return Err(storage::bad_request(
                    "Некорректная длительность видео очереди",
                ));
            }
            let (bytes, mtime_ns) =
                crate::inference_stream::source_stamp(&source).map_err(storage::bad_request)?;
            queue_snapshot = json!({"weight":duration,"source":{"bytes":bytes,"mtime_ns":mtime_ns},"court":court_revisions[index]});
        }
        let mut status = json!({
            "schema":SCHEMA,"id":run_id,"project_id":project_id,"video":scoped.video,
            "status":"queued","stage":"В очереди","progress_percent":0.0,
            "started_ms":if index == 0 { Some(epoch_ms()) } else { None },
            "finished_ms":null,"stages":[],"stage_samples":[],
            "profile":{"gpu":scoped.gpu,"post":scoped.post},
            "mode":scoped.mode,"source_analysis_id":scoped.source_analysis_id,
            "client_request_id":scoped.client_request_id,
            "analysis_range":scoped.analysis_range,
            "gpu_model_stack":requested_gpu_model_stack(scoped.gpu.person_detector),
            "pose_pipeline_policy":cpu_retrack::POSE_REFINEMENT_POLICY,
            "zero_copy_request":zero_copy_requested(),"zero_copy_active":false,
            "rally_block_pipeline":rally_pipeline_enabled(&scoped),
            "gpu_jobs":{},"cpu_runs":{},"analysis_id":null,
            "gpu_rally_mask":null,"gpu_rally_mask_sha256":null,
            "postprocessing_id":null,"current_gpu_job_id":null,
            "source_identity":null,"gpu_reused":false,"result_reused":false,
            "reused_from_id":null,"pipeline_complete":false,"completion_quality":null,"error":null,
            "queue_id":queue_id,"queue_runs":if all_videos { &ids[..] } else { &[] },
            "queue_start_video":if all_videos { Some(&start_video) } else { None },
            "queue_weight_sec":queue_snapshot["weight"],"queued_source_identity":queue_snapshot["source"],
            "queued_court_revision":queue_snapshot["court"]
        });
        status["queue_profiles_sha256"] = json!(queue_profiles_sha256);
        status["project_changed_stages"] = changed.clone();
        status["baseline"] = json!(scoped.baseline);
        status["source_launch_id"] = json!(scoped.source_launch_id);
        jobs.push(QueuedRun {
            id: run_id.clone(),
            request: scoped,
            path: root.join(run_id).join("status.json"),
            status,
        });
    }
    let mut created = Vec::new();
    let persisted = (|| -> Result<(), String> {
        for job in &jobs {
            let dir = job.path.parent().ok_or("Missing run directory")?;
            fs::create_dir(dir).map_err(|e| format!("Создание запуска: {e}"))?;
            created.push(dir.to_owned());
            save(&job.path, &job.status)?;
        }
        log_queued_start(&jobs[0])?;
        save(&root.join("latest.json"), &json!({"id":id}))
    })();
    if let Err(error) = persisted {
        for dir in created {
            let _ = fs::remove_dir_all(dir);
        }
        return Err(storage::internal(error));
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    *slot = Some(Running {
        project_id: project_id.clone(),
        id: id.clone(),
        cancel: cancelled.clone(),
        queue_runs: ids,
    });
    tokio::spawn(run_project_queue(scoped_state, project_id, jobs, cancelled));
    Ok(Json(
        json!({"schema":SCHEMA,"id":id,"status":"queued","queue_id":queue_id}),
    ))
}

pub(super) fn post_queue_sources(
    root: &Path,
    project: &str,
    launch: &str,
    videos: &[String],
    request: &StartRequest,
) -> Result<BTreeMap<String, String>, ApiError> {
    let names = storage::read_json(
        &root
            .parent()
            .ok_or_else(|| storage::bad_request("Invalid project root"))?
            .join("native_analysis_names.json"),
    )?
    .unwrap_or_else(|| json!({}));
    if names[format!("hidden_launch:{launch}")] == true {
        return Err(storage::bad_request("Первая фаза проекта удалена"));
    }
    let rows = read_queue_rows(root, project, launch)?;
    let mut sources = BTreeMap::new();
    for row in rows {
        let video = row["video"]
            .as_str()
            .ok_or_else(|| storage::bad_request("Нет видео первой фазы"))?;
        let source = row["analysis_id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or_else(|| storage::bad_request(format!("Нет результата первой фазы: {video}")))?;
        if row["mode"] != "full"
            || sources
                .insert(video.to_owned(), source.to_owned())
                .is_some()
        {
            return Err(storage::bad_request("Некорректная первая фаза проекта"));
        }
    }
    if sources.len() != videos.len()
        || videos.iter().any(|video| !sources.contains_key(video))
        || sources.get(&request.video) != request.source_analysis_id.as_ref()
    {
        return Err(storage::bad_request(
            "Первая фаза не содержит GPU-результаты всех видео проекта",
        ));
    }
    Ok(sources)
}

pub(super) fn queue_video_order(project: &Value, first: &str) -> Result<Vec<String>, ApiError> {
    let videos = project["videos"]
        .as_array()
        .ok_or_else(|| storage::bad_request("Нет видео проекта"))?;
    if !videos.iter().any(|video| video.as_str() == Some(first)) {
        return Err(storage::bad_request("Видео не принадлежит проекту"));
    }
    let mut ordered = vec![first.to_owned()];
    for video in videos {
        let video = video
            .as_str()
            .ok_or_else(|| storage::bad_request("Некорректное видео проекта"))?;
        if !ordered.iter().any(|item| item == video) {
            ordered.push(video.to_owned());
        }
    }
    if ordered.len() > 100 {
        return Err(storage::bad_request("Очередь проекта ограничена 100 видео"));
    }
    Ok(ordered)
}

pub(super) struct QueuedRun {
    pub(super) id: String,
    pub(super) request: StartRequest,
    pub(super) path: PathBuf,
    pub(super) status: Value,
}

fn log_queued_start(job: &QueuedRun) -> Result<(), String> {
    log_native(
        &job.path,
        "Запуск",
        "studio_pipeline::start",
        json!({
            "project_id":job.request.project_id,"video":job.request.video,"gpu":job.request.gpu,
            "post":job.request.post,"mode":job.request.mode,"source_analysis_id":job.request.source_analysis_id,
            "client_request_id":job.request.client_request_id,"queue_id":job.status["queue_id"]
        }),
    )
}

fn mark_unstarted(job: &mut QueuedRun, cancelled: bool, error: Option<&str>) {
    job.status["status"] = json!(if cancelled {
        "cancelled"
    } else {
        "interrupted"
    });
    job.status["stage"] = json!(if cancelled {
        "Очередь отменена"
    } else {
        "Не запущен: ошибка предыдущего видео"
    });
    job.status["error"] = json!(error);
    job.status["finished_ms"] = json!(epoch_ms());
    if let Err(error) = save(&job.path, &job.status) {
        eprintln!("Queue status {}: {error}", job.id);
    }
}

pub(super) fn independent_queues_requested(value: Option<&str>) -> bool {
    matches!(value, None | Some("1") | Some("true"))
}

pub(super) fn independent_profile(request: &StartRequest) -> bool {
    request.mode == PipelineMode::Full
        && rally_pipeline_enabled(request)
        && request.gpu.person_detector == DetectorVariant::RfDetrMedium
        && request.gpu.gpu_memory_limit_mb == 0
}

async fn run_project_queue(
    state: Arc<AppState>,
    project: String,
    jobs: Vec<QueuedRun>,
    cancel: Arc<AtomicBool>,
) {
    let first = jobs[0].id.clone();
    let independent_requested = independent_queues_requested(
        std::env::var("VOLLEY_INDEPENDENT_GPU_QUEUES")
            .ok()
            .as_deref(),
    ) && jobs.len() > 1
        && jobs.iter().all(|job| independent_profile(&job.request));
    let queue_permit = if independent_requested {
        acquire_gpu(&state.inference_limit, &cancel).await.ok()
    } else {
        None
    };
    let mut turns = video_turns(jobs.len());
    if queue_permit.is_some() {
        let queues = Arc::new(inference_full::stage_queue::IndependentStages::default());
        for turn in &mut turns {
            turn.independent = Some(queues.clone());
        }
    }
    let mut pending = jobs.into_iter().zip(turns).enumerate();
    let mut workers = tokio::task::JoinSet::new();
    let mut failed = false;
    loop {
        while workers.len() < 2 && !failed && !cancel.load(Ordering::Acquire) {
            let Some((index, (mut job, turn))) = pending.next() else {
                break;
            };
            if index > 0 {
                job.status["started_ms"] = json!(epoch_ms());
                if let Err(error) =
                    save(&job.path, &job.status).and_then(|()| log_queued_start(&job))
                {
                    mark_unstarted(&mut job, false, Some(&error));
                    failed = true;
                    cancel.store(true, Ordering::Release);
                    break;
                }
            }
            let app = state.clone();
            let cancellation = cancel.clone();
            let project = project.clone();
            workers.spawn(async move {
                let path = job.path.clone();
                let id = job.id.clone();
                let worker = tokio::spawn(perform(app, job, cancellation, turn));
                supervise_pipeline_worker(worker, manager(), &path, &project, &id, true).await;
                read(&path).is_ok_and(|status| status["status"] == "complete")
            });
        }
        let Some(outcome) = workers.join_next().await else {
            break;
        };
        if !matches!(outcome, Ok(true)) && !cancel.load(Ordering::Acquire) {
            failed = true;
            cancel.store(true, Ordering::Release);
        }
    }
    for (_, (mut job, _)) in pending {
        mark_unstarted(
            &mut job,
            !failed && cancel.load(Ordering::Acquire),
            failed.then_some("Предыдущий анализ не завершился успешно"),
        );
    }
    let mut slot = manager().lock().await;
    drop(queue_permit);
    drop(state);
    if slot
        .as_ref()
        .is_some_and(|active| active.contains_run(&project, &first))
    {
        *slot = None;
    }
}
