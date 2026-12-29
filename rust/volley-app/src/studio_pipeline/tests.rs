use super::*;

#[test]
fn queue_focus_does_not_hide_running_or_failed_video() {
    let mut rows = vec![
        json!({"id":"first","started_ms":1,"status":"running"}),
        json!({"id":"second","started_ms":2,"status":"running"}),
        json!({"id":"third","status":"queued"}),
    ];
    assert_eq!(queue_focus(&rows).unwrap()["id"], "first");
    rows[0]["stage"] = json!("Ожидание очереди игроков");
    rows[1]["stage"] = json!("GPU · VBallNet: траектория мяча и розыгрыши");
    rows[1]["stage_id"] = json!("ball");
    assert_eq!(queue_focus(&rows).unwrap()["id"], "second");
    rows[0]["stage"] = json!("GPU · RF-DETR: игровые интервалы");
    rows[1]["stage"] = json!("Ожидание очереди VBallNet");
    assert_eq!(queue_focus(&rows).unwrap()["id"], "first");
    rows[0]["status"] = json!("complete");
    assert_eq!(queue_focus(&rows).unwrap()["id"], "second");
    rows[0]["status"] = json!("failed");
    rows[1]["status"] = json!("cancelled");
    assert_eq!(queue_focus(&rows).unwrap()["id"], "first");
}

#[test]
fn project_queue_profiles_are_shared_and_validated() {
    let input = json!({
        "project_id":"abc123def456","video":"a.mp4",
        "baseline":{"launch":"a".repeat(32)},
        "gpu":{"pose_stride":1},
        "video_profiles":{
            "a.mp4":{"gpu":{"pose_stride":1}},
            "b.mp4":{"gpu":{"pose_stride":5,"person_detector":"rfdetr-large"},
                "post":{"interpolate_players":false}}
        }
    });
    let request: StartRequest = serde_json::from_value(input.clone()).unwrap();
    let videos = vec!["a.mp4".to_owned(), "b.mp4".to_owned()];
    assert!(validate_queue_profiles(&request, &videos, true).is_err());
    let mut input = input;
    input["video_profiles"]["b.mp4"] = input["video_profiles"]["a.mp4"].clone();
    let request: StartRequest = serde_json::from_value(input.clone()).unwrap();
    assert!(validate_queue_profiles(&request, &videos, true).is_ok());
    let a = request.scoped_to_video("a.mp4");
    let b = request.scoped_to_video("b.mp4");
    assert_eq!(a.gpu.pose_stride, 1);
    assert_eq!(b.gpu.pose_stride, 1);
    assert_eq!(json!(b.baseline), input["baseline"]);
    assert_eq!(json!(a.gpu), json!(b.gpu));
    assert!(a.post.interpolate_players);
    assert_eq!(json!(a.post), json!(b.post));
    assert!(a.video_profiles.is_empty() && b.video_profiles.is_empty());
    assert!(validate_queue_profiles(&request, &videos, false).is_err());
    let mut missing = input.clone();
    missing["video_profiles"]
        .as_object_mut()
        .unwrap()
        .remove("b.mp4");
    let missing: StartRequest = serde_json::from_value(missing).unwrap();
    assert!(validate_queue_profiles(&missing, &videos, true).is_err());
    let mut invalid = input.clone();
    invalid["video_profiles"]["b.mp4"]["gpu"]["pose_stride"] = json!(0);
    let invalid: StartRequest = serde_json::from_value(invalid).unwrap();
    assert!(validate_queue_profiles(&invalid, &videos, true).is_err());
    let mut wrong_primary = input;
    wrong_primary["video_profiles"]["a.mp4"]["gpu"]["pose_stride"] = json!(9);
    let wrong_primary: StartRequest = serde_json::from_value(wrong_primary).unwrap();
    assert!(validate_queue_profiles(&wrong_primary, &videos, true).is_err());
}

#[test]
fn project_launch_catalog_keeps_hundred_video_members_under_one_id() {
    let project = "abc123def456";
    let directory = std::env::temp_dir().join(format!("volley-launch-{}", Uuid::new_v4()));
    let root = directory.join("native_studio_pipelines");
    fs::create_dir_all(&root).unwrap();
    let ids: Vec<_> = (1..=100).map(|id| format!("{id:032x}")).collect();
    let queue = &ids[0];
    for (index, id) in ids.iter().enumerate() {
        let path = root.join(id);
        fs::create_dir(&path).unwrap();
        save(
            &path.join("status.json"),
            &json!({
                "schema":SCHEMA,"project_id":project,"id":id,"queue_id":queue,"queue_runs":ids,
                "mode":"full","video":format!("video-{index}.mp4"),"started_ms":1700000000000_u64,
                "analysis_id":format!("{:032x}",1000+index),
                "postprocessing_id":format!("{:032x}",2000+index)
            }),
        )
        .unwrap();
    }
    let launches = project_launches(&directory, project).unwrap();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0]["id"], queue.as_str());
    assert_eq!(launches[0]["members"].as_array().unwrap().len(), 100);
    assert_eq!(launches[0]["members"][99]["video"], "video-99.mp4");
    storage::write_json_atomic(
        &directory.join("native_analysis_names.json"),
        &json!({format!("launch:{queue}"):"Saved name",format!("hidden_launch:{queue}"):true}),
    )
    .unwrap();
    let launches = project_launches(&directory, project).unwrap();
    assert_eq!(launches[0]["hidden"], true);
    assert_eq!(launches[0]["display_name"], "Saved name");
    let bad_path = root.join(&ids[99]).join("status.json");
    let mut bad = read(&bad_path).unwrap();
    bad["queue_id"] = json!("f".repeat(32));
    save(&bad_path, &bad).unwrap();
    assert!(project_launches(&directory, project).unwrap().is_empty());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn post_queue_uses_exact_gpu_source_per_video() {
    let project = "abc123def456";
    let directory = std::env::temp_dir().join(format!("volley-post-queue-{}", Uuid::new_v4()));
    let root = directory.join("native_studio_pipelines");
    fs::create_dir_all(&root).unwrap();
    let launch = "1".repeat(32);
    let second = "2".repeat(32);
    let a = "a".repeat(32);
    let b = "b".repeat(32);
    let ids = [&launch, &second];
    for (index, (id, video, analysis)) in [(&launch, "a.mp4", &a), (&second, "b.mp4", &b)]
        .into_iter()
        .enumerate()
    {
        let path = root.join(id);
        fs::create_dir(&path).unwrap();
        save(
            &path.join("status.json"),
            &json!({
                "schema":SCHEMA,"project_id":project,"id":id,"queue_id":launch,"queue_runs":ids,
                "mode":"full","video":video,"analysis_id":analysis,"started_ms":index as u64
            }),
        )
        .unwrap();
    }
    let videos = vec!["b.mp4".to_owned(), "a.mp4".to_owned()];
    let mut request: StartRequest = serde_json::from_value(json!({
        "project_id":project,"video":"b.mp4","mode":"post",
        "source_analysis_id":b,"source_launch_id":launch
    }))
    .unwrap();
    let sources = post_queue_sources(&root, project, &launch, &videos, &request).unwrap();
    assert_eq!(sources["a.mp4"], a);
    assert_eq!(sources["b.mp4"], b);
    request.source_analysis_id = Some(a);
    assert!(post_queue_sources(&root, project, &launch, &videos, &request).is_err());
    assert!(post_queue_sources(&root, project, &launch, &videos[..1], &request).is_err());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn project_queue_orders_selected_video_first_without_duplicates() {
    let project = json!({"videos":["second.mp4","first.mp4","second.mp4"]});
    assert_eq!(
        queue_video_order(&project, "first.mp4").unwrap(),
        vec!["first.mp4", "second.mp4"]
    );
    assert!(queue_video_order(&project, "missing.mp4").is_err());
}

#[test]
fn queue_remaining_uses_whole_project_elapsed_and_includes_pending_videos() {
    let rows = [
        json!({"status":"complete","started_ms":1000,"finished_ms":31000,
            "queue_weight_sec":25.0,"progress_percent":100.0}),
        json!({"status":"running","started_ms":31000,
            "queue_weight_sec":75.0,"progress_percent":33.333333333333336}),
        json!({"status":"queued","queue_weight_sec":100.0,"progress_percent":0.0}),
    ];
    let summary = queue_progress(&rows, true, 61000);
    assert_eq!(summary["started_ms"], 1000);
    assert_eq!(summary["elapsed_ms"], 60000);
    assert_eq!(summary["progress_percent"], 25.0);
    assert_eq!(summary["remaining_ms"], 180000);
    assert!(queue_progress(&rows, false, 61000)["remaining_ms"].is_null());
    assert!(queue_progress(&rows, true, 2000)["remaining_ms"].is_null());
    let mut failed = rows.clone();
    failed[0]["status"] = json!("failed");
    assert!(queue_progress(&failed, true, 61000)["remaining_ms"].is_null());
    assert_eq!(progress_remaining(60000, 50.0), Some(60000));
    assert_eq!(progress_remaining(1000, 50.0), None);
    assert_eq!(progress_remaining(60000, 0.0), None);
    assert_eq!(progress_remaining(60000, 100.0), None);
    assert_eq!(progress_remaining(60000, f64::NAN), None);
}

#[test]
fn queue_progress_uses_video_duration_and_never_completes_pending_video() {
    let rows = vec![
        json!({"id":"first","video":"a.mp4","status":"complete","progress_percent":100.0,
            "queue_weight_sec":20.0,"analysis_frames_processed":100,"rallies_published":30,"touch_detector_count":12,"touch_attribution_count":8,"servers_assigned":3,"serves_total":4,"rally_score_count":27,"gpu_rally_mask":{"merged":[[0,30]]}}),
        json!({"id":"second","video":"b.mp4","status":"running","progress_percent":25.0,
            "queue_weight_sec":80.0,"stage_id":"players","touch_detector_count":7,"touch_attribution_count":4,"servers_assigned":2,"serves_total":2,"rally_score_count":0,"stages":[{"id":"ball","frames_processed":200},{"id":"players","frames_processed":40}],"rally_stage_progress":{"pose":{"rallies_total":20,"state":"running"}}}),
        json!({"id":"third","video":"c.mp4","status":"queued","progress_percent":0.0,
            "queue_weight_sec":100.0}),
    ];
    let summary = queue_progress(&rows, true, 0);
    assert_eq!(summary["progress_percent"], 20.0);
    assert_eq!(summary["completed_videos"], 1);
    assert_eq!(summary["frames_processed"], 300);
    assert_eq!(summary["touch_detector_count"], 19);
    assert_eq!(summary["touch_attribution_count"], 12);
    assert_eq!(summary["servers_assigned"], 5);
    assert_eq!(summary["serves_total"], 6);
    assert_eq!(summary["rally_score_count"], 27);
    assert_eq!(summary["videos"][0]["rally_score_count"], 27);
    assert_eq!(summary["videos"][1]["rally_score_count"], 0);
    assert!(summary["videos"][2]["rally_score_count"].is_null());
    assert_eq!(summary["videos"][0]["touch_attribution_count"], 8);
    assert_eq!(summary["videos"][0]["touch_detector_count"], 12);
    assert_eq!(summary["videos"][1]["touch_detector_count"], 7);
    assert!(summary["videos"][2]["touch_detector_count"].is_null());
    assert_eq!(summary["rallies_total"], 50);
    assert_eq!(summary["total_videos"], 3);
    assert_eq!(summary["videos"][0]["rallies_total"], 30);
    assert_eq!(summary["videos"][1]["rallies_total"], 20);
    assert!(summary["videos"][1]["ball_frames_total"].is_null());
    assert!(summary["videos"][2]["ball_frames_total"].is_null());
    assert_eq!(
        summary["videos"][1]["rally_stage_progress"]["pose"]["state"],
        "running"
    );
    assert!(summary["videos"][2]["rallies_total"].is_null());
    let interrupted = queue_progress(&rows, false, 0);
    assert_eq!(interrupted["videos"][1]["status"], "interrupted");
    assert!(interrupted["videos"][1]["rally_stage_progress"].is_null());
    assert_eq!(interrupted["videos"][2]["status"], "interrupted");
    assert_eq!(interrupted["progress_percent"], 20.0);
}
#[test]
fn queue_current_ball_input_exposes_its_own_frame_budget() {
    let rows = [
        json!({"status":"running","stage_id":"boxes",
            "stages":[{"id":"ball","frames_processed":100,"frames_total":100}]}),
        json!({"status":"running","stage_id":"ball","stages":[{"id":"ball",
            "frames_processed":45,"frames_total":250}]}),
    ];
    let summary = queue_progress(&rows, true, 0);
    assert!(summary["videos"][0]["ball_frames_total"].is_null());
    assert_eq!(summary["videos"][1]["frames_processed"], 45);
    assert_eq!(summary["videos"][1]["ball_frames_total"], 250);
    assert!(queue_progress(&rows, false, 0)["videos"][1]["ball_frames_total"].is_null());
}

#[test]
fn active_analysis_sources_match_only_the_requested_video_and_artifact() {
    let status = json!({
        "video":"match.mp4",
        "source_analysis_id":"primary",
        "analysis_id":"fusion",
        "reused_from_id":"previous",
        "gpu_jobs":{"ball":"ball-run","players":"person-run"},
        "cpu_runs":{"tracking":"track-run"}
    });
    for artifact in [
        "primary",
        "fusion",
        "previous",
        "ball-run",
        "person-run",
        "track-run",
    ] {
        assert!(status_uses_analysis(&status, "match.mp4", artifact));
        assert!(!status_uses_analysis(&status, "other.mp4", artifact));
    }
    assert!(!status_uses_analysis(&status, "match.mp4", "unrelated"));
}

#[tokio::test]
async fn crashed_analysis_worker_records_failure_and_frees_run_slot() {
    let root = std::env::temp_dir().join(format!("volley-pipeline-panic-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("status.json");
    let run_id = "panic-worker";
    let project_id = "isolated-test";
    save(
        &path,
        &json!({
            "schema": SCHEMA,
            "id": run_id,
            "project_id": project_id,
            "status": "running",
            "stage": "Ball Stabilizer",
            "pipeline_complete": false,
            "stages": [{"started_ms": epoch_ms(), "finished_ms": null}],
            "finished_ms": null,
            "current_gpu_job_id": null,
        }),
    )
    .unwrap();
    let slot = Mutex::new(Some(Running {
        id: run_id.into(),
        project_id: project_id.into(),
        cancel: Arc::new(AtomicBool::new(false)),
        queue_runs: Vec::new(),
    }));
    let worker = tokio::spawn(async { panic!("segment end is observed") });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        supervise_pipeline_worker(worker, &slot, &path, project_id, run_id, false),
    )
    .await
    .unwrap();
    assert!(slot.lock().await.is_none());
    let result = read(&path).unwrap();
    assert_eq!(result["status"], "failed");
    assert_eq!(result["failed_stage"], "Ball Stabilizer");
    assert!(result["error"]
        .as_str()
        .unwrap()
        .contains("segment end is observed"));
    assert!(result["finished_ms"].as_u64().is_some());
    assert!(result["stages"][0]["finished_ms"].as_u64().is_some());
    let events = fs::read_to_string(path.with_file_name("events.jsonl")).unwrap();
    assert!(events.contains("segment end is observed"));
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn crashed_analysis_worker_releases_slot_even_if_status_is_unreadable() {
    let slot = Mutex::new(Some(Running {
        id: "panic-worker".into(),
        project_id: "isolated-test".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        queue_runs: Vec::new(),
    }));
    let missing = std::env::temp_dir().join(format!("missing-pipeline-{}", Uuid::new_v4()));
    let worker = tokio::spawn(async { panic!("unrecoverable worker") });
    supervise_pipeline_worker(
        worker,
        &slot,
        &missing,
        "isolated-test",
        "panic-worker",
        false,
    )
    .await;
    assert!(slot.lock().await.is_none());
}
#[test]
fn clear_history_excludes_active_run_after_background_scan() {
    let root = std::env::temp_dir().join(format!("volley-history-lock-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let mut ids = BTreeSet::new();
    ids.insert("a".repeat(32));
    ids.insert("b".repeat(32));
    let active = "b".repeat(32);
    assert_eq!(
        persist_hidden_history(&root, ids, Some(&active)).unwrap(),
        1
    );
    assert_eq!(
        hidden_history(&root).unwrap(),
        BTreeSet::from(["a".repeat(32)])
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_shared_rally_scoped_pose_sources_can_be_reused() {
    for decoder in [
        "gpu_resident_nvdec_primary_v1",
        "shared_primary_native_rgb_v2",
    ] {
        assert!(shared_pose_source(&json!({"decode_pipeline":decoder})));
    }
    for decoder in ["standalone_original_video", "", "original_rgb24_full_video"] {
        assert!(!shared_pose_source(&json!({"decode_pipeline":decoder})));
    }
    assert!(!shared_pose_source(&Value::Null));
}
#[test]
fn shared_pose_reports_published_counts_and_shared_gpu_stage_duration() {
    let pipeline = json!({"stages":[
        {"id":"players","started_ms":1000,"finished_ms":37000,"duration_ms":36000},
        {"id":"fusion","started_ms":37000,"finished_ms":38000,"duration_ms":1000}
    ]});
    let pose = json!({"sampled_frames":175,"eligible_pose_frames":50,"inferred_pose_frames":42,"player_poses":612});
    let metrics = shared_pose_metrics(&pipeline, &pose);
    assert_eq!(metrics["source_stage_id"], "players");
    assert_eq!(metrics["sampled_frames"], 175);
    assert_eq!(metrics["eligible_pose_frames"], 50);
    assert_eq!(metrics["inferred_pose_frames"], 42);
    assert_eq!(metrics["player_poses"], 612);
    assert_eq!(metrics["duration_ms"], 36000);
    assert_eq!(metrics["started_ms"], 1000);
    assert_eq!(metrics["finished_ms"], 37000);
}

#[test]
fn pipeline_stage_ids_are_stable() {
    assert_eq!(pipeline_stage_id("Проверка кэша VBallNet"), "ball_cache");
    assert_eq!(pipeline_stage_id("Проверка исходного видео"), "video");
    assert_eq!(pipeline_stage_id("Ожидание очереди RTMPose"), "other");
    assert_eq!(pipeline_stage_id("Ожидание очереди ReID"), "other");
    assert_eq!(
        pipeline_stage_id("GPU · VBallNet: траектория мяча и розыгрыши"),
        "ball"
    );
    assert_eq!(
        pipeline_stage_id("Интерполяция траектории мяча · Ball Stabilizer"),
        "ball_stabilizer"
    );
    assert_eq!(pipeline_stage_id("Ground Detector"), "rallies");
    assert_eq!(pipeline_stage_id("Serve Detector"), "serve_detector");
    assert_eq!(pipeline_stage_id("Net Detector"), "net_detector");
    assert_eq!(pipeline_stage_id("Sand Detector"), "sand_detector");
    assert_eq!(
        pipeline_stage_id("Under Net Detector"),
        "under_net_detector"
    );
    assert_eq!(
        pipeline_stage_id("Ball Hold Detector"),
        "ball_hold_detector"
    );
    assert_eq!(pipeline_stage_id("Touch Detector"), "touch_detector");
    assert_eq!(pipeline_stage_id("Touch Attribution"), "touches");
    assert_eq!(pipeline_stage_id("Pose Geometry"), "touches");
    assert_eq!(pipeline_stage_id("Rally Detector"), "rallies");
    assert_eq!(pipeline_stage_id("Поиск розыгрышей"), "rallies");
    assert_eq!(
        pipeline_stage_id("GPU · RF-DETR + RTMPose: игровые интервалы"),
        "players"
    );
    assert_eq!(pipeline_stage_id("GPU · RTMPose-M: позы игроков"), "pose");
    assert_eq!(
        pipeline_stage_id("Объединение · VBallNet и рамки игроков"),
        "fusion"
    );
    assert_eq!(pipeline_stage_id("CPU · Связывание рамок игроков"), "boxes");
    assert_eq!(pipeline_stage_id("Постобработка · Track ID"), "tracking");
    assert_eq!(
        pipeline_stage_id("Постобработка · касания в первичных розыгрышах"),
        "touches"
    );
    assert_eq!(pipeline_stage_id("Rally Score"), "rally_score");
    assert_eq!(pipeline_stage_id("Публикация розыгрышей"), "publish");
    assert_eq!(
        pipeline_stage_id("Постобработка · автоматическая привязка игроков"),
        "identity"
    );
    assert_eq!(
        pipeline_stage_id("Монтажная временная разметка"),
        "material"
    );
}

#[test]
fn completion_quality_distinguishes_identity_failure_from_pending_review() {
    assert_eq!(json!(CompletionQuality::IdentityFailed), "identity_failed");
    assert_eq!(
        json!(CompletionQuality::IdentityReviewRequired),
        "identity_review_required"
    );
    assert_eq!(
        completion_quality(
            PipelineMode::Full,
            &json!({"automatic_identity_error":"OpenVINO unavailable"})
        ),
        CompletionQuality::IdentityFailed
    );
    assert_eq!(
        completion_quality(
            PipelineMode::Post,
            &json!({"automatic_identity_complete":false})
        ),
        CompletionQuality::IdentityReviewRequired
    );
    assert_eq!(
        completion_quality(
            PipelineMode::Post,
            &json!({"automatic_identity_complete":true})
        ),
        CompletionQuality::Complete
    );
    assert_eq!(
        completion_quality(
            PipelineMode::Gpu,
            &json!({"automatic_identity_error":"OpenVINO unavailable"})
        ),
        CompletionQuality::Complete
    );
}

#[tokio::test]
async fn admission_serializes_incompatible_run_starts() {
    let first = admission_guard().await;
    let next = tokio::spawn(async move {
        let _second = admission_guard().await;
    });
    tokio::task::yield_now().await;
    assert!(!next.is_finished());
    drop(first);
    tokio::time::timeout(std::time::Duration::from_secs(5), next)
        .await
        .expect("second admission must proceed after first releases")
        .expect("waiting admission must finish");
}

#[test]
fn accepted_late_cancel_overrides_success_and_failure() {
    assert_eq!(cancelled_outcome(Ok(()), true), Err("cancelled".into()));
    assert_eq!(
        cancelled_outcome(Err("cpu error".into()), true),
        Err("cancelled".into())
    );
    assert_eq!(cancelled_outcome(Ok(()), false), Ok(()));
    assert_eq!(
        cancelled_outcome(Err("cpu error".into()), false),
        Err("cpu error".into())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an isolated video, model root and local CUDA"]
async fn real_touch_guided_pose_full_analysis() {
    let base = PathBuf::from(std::env::var("VOLLEY_AB_DATA_ROOT").unwrap());
    let source = PathBuf::from(std::env::var("VOLLEY_AB_SOURCE").unwrap());
    assert!(!base.exists(), "A/B requires a fresh data root");
    let project_id = "abc123def456";
    let video = "experiment.mp4";
    let uploads = base.join("uploads/project_sources");
    fs::create_dir_all(&uploads).unwrap();
    fs::copy(source, uploads.join(video)).unwrap();
    fs::create_dir_all(base.join("projects").join(project_id)).unwrap();
    storage::write_json_atomic(
        &base.join("projects/projects.json"),
        &json!({"schema":1,"projects":[{"id":project_id,"videos":[video]}]}),
    )
    .unwrap();
    let state = Arc::new(AppState {
        repository_root: PathBuf::from(std::env::var("VOLLEY_AB_MODEL_ROOT").unwrap()),
        data_root: base.clone(),
        writes_enabled: true,
        analysis_write_lease: None,
        montage: std::sync::Arc::new(crate::montage::MontageManager::new()),
        preparation: std::sync::Arc::new(crate::preparation::PreparationManager::new()),
        preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        quick_reel: std::sync::Arc::new(crate::quick_reel::QuickReelManager::new()),
        inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        full_inference: std::sync::Arc::new(crate::inference_full::FullInferenceManager::new()),
    });
    let request = serde_json::from_value::<StartRequest>(json!({
        "project_id":project_id,"video":video,"mode":"full",
        "gpu":{"pose_stride":1,"pose_mode":"photo","person_detector":"rfdetr-medium"}
    }))
    .unwrap();
    let started = std::time::Instant::now();
    let Json(queued) = start(State(state), HeaderMap::new(), Json(request))
        .await
        .unwrap();
    let path = base
        .join("projects")
        .join(project_id)
        .join("native_studio_pipelines")
        .join(queued["id"].as_str().unwrap())
        .join("status.json");
    tokio::time::timeout(std::time::Duration::from_secs(900), async {
        while has_active().await {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let result = read(&path).unwrap();
    println!(
        "POSE_AB full_ms={} status_path={}",
        started.elapsed().as_millis(),
        path.display()
    );
    assert_eq!(result["status"], "complete", "{result}");
    let stages = result["stages"].as_array().unwrap();
    let position = |id| stages.iter().position(|stage| stage["id"] == id).unwrap();
    assert!(position("serve_detector") < position("touch_detector"));
    assert!(position("touch_detector") < position("net_detector"));
    assert!(position("net_detector") < position("sand_detector"));
    assert!(position("sand_detector") < position("under_net_detector"));
    assert!(position("under_net_detector") < position("ball_hold_detector"));
    assert!(position("ball_hold_detector") < position("rallies"));
    assert!(position("rallies") < position("players"));
    assert!(position("players") < position("touches"));
    let progress = &result["rally_stage_progress"];
    assert_eq!(progress["boxes"]["state"], "complete");
    assert_eq!(progress["pose"]["state"], "complete");
    assert!(
        progress["boxes"]["started_ms"].as_u64().unwrap()
            <= progress["pose"]["started_ms"].as_u64().unwrap()
    );
    assert_eq!(
        result["primary_tracking"]["pose_sampling"],
        cpu_retrack::pose_sampling_contract(Default::default(), Default::default()),
    );
}

#[test]
fn independent_queue_defaults_on_for_medium_full_analysis_with_auto_reid() {
    let mut req: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"first.mp4","mode":"full"
    }))
    .unwrap();
    assert!(independent_profile(&req));
    assert!(independent_queues_requested(None));
    assert!(independent_queues_requested(Some("1")));
    assert!(!independent_queues_requested(Some("0")));
    req.gpu.gpu_memory_limit_mb = 4096;
    assert!(!independent_profile(&req));
    req.gpu.gpu_memory_limit_mb = 0;
    req.gpu.person_detector = DetectorVariant::RfDetrLarge;
    assert!(!independent_profile(&req));
    req.gpu.person_detector = DetectorVariant::RfDetrMedium;
    req.gpu.pose_enabled = false;
    assert!(!independent_profile(&req));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated example and native CUDA/ORT"]
async fn project_queue_two_videos_cuda_stage_handoff() {
    let base = PathBuf::from(std::env::var("VOLLEY_AB_DATA_ROOT").unwrap());
    let source = PathBuf::from(std::env::var("VOLLEY_AB_SOURCE").unwrap());
    assert!(!base.exists(), "A/B requires a fresh data root");
    let project_id = "abc123def456";
    let videos = ["first.mp4", "second.mp4"];
    let uploads = base.join("uploads/project_sources");
    fs::create_dir_all(&uploads).unwrap();
    for video in videos {
        fs::copy(&source, uploads.join(video)).unwrap();
        write_test_court(
            &base,
            project_id,
            video,
            &json!({"court":[[0.08,0.2],[0.92,0.2],[0.97,0.9],[0.03,0.9]],
                "net":[[0.08,0.48],[0.92,0.48]]}),
        );
    }
    fs::create_dir_all(base.join("projects").join(project_id)).unwrap();
    storage::write_json_atomic(
        &base.join("projects/projects.json"),
        &json!({"schema":1,"projects":[{"id":project_id,"videos":videos}]}),
    )
    .unwrap();
    let state = Arc::new(AppState {
        repository_root: PathBuf::from(std::env::var("VOLLEY_AB_MODEL_ROOT").unwrap()),
        data_root: base.clone(),
        writes_enabled: true,
        analysis_write_lease: None,
        montage: std::sync::Arc::new(crate::montage::MontageManager::new()),
        preparation: std::sync::Arc::new(crate::preparation::PreparationManager::new()),
        preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        quick_reel: std::sync::Arc::new(crate::quick_reel::QuickReelManager::new()),
        inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        full_inference: std::sync::Arc::new(crate::inference_full::FullInferenceManager::new()),
    });
    let reid = std::env::var("VOLLEY_AB_REID_DEVICE").unwrap_or_else(|_| "cpu".into());
    let request = serde_json::from_value::<StartRequest>(json!({
        "project_id":project_id,"video":videos[0],"mode":"full",
        "gpu":{"pose_stride":1,"parallel_rally_poses":false,"primary_rallies":{"min_trajectory_seconds":1.0}},
        "post":{"reid_device":reid,"reid_buffer_mib":0},
        "video_profiles":{
            "first.mp4":{"gpu":{"pose_stride":1,"parallel_rally_poses":false,"primary_rallies":{"min_trajectory_seconds":1.0}},
                "post":{"reid_device":reid,"reid_buffer_mib":0}},
            "second.mp4":{"gpu":{"pose_stride":1,"parallel_rally_poses":false,"primary_rallies":{"min_trajectory_seconds":1.0}},
                "post":{"reid_device":reid,"reid_buffer_mib":0}}
        }
    })).unwrap();
    let Json(queued) = start_project(State(state.clone()), HeaderMap::new(), Json(request))
        .await
        .unwrap();
    let queue_id = queued["queue_id"].as_str().unwrap();
    let root = folder(&state, project_id, false).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(180), async {
        while has_active().await {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let rows = read_queue_rows(&root, project_id, queue_id).unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        println!(
            "VIDEO {} state={} error={} stages={}",
            row["video"], row["status"], row["error"], row["stages"]
        );
        assert_eq!(row["status"], "complete", "{}", row["error"]);
        assert!(row["phase1_checkpoint_key"].as_str().is_some());
    }
    let stage_start = |row: &Value, id: &str| {
        row["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()["started_ms"]
            .as_u64()
            .unwrap()
    };
    for row in &rows {
        let first_phase_stages = row["stages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|stage| stage["id"].as_str())
            .filter(|id| {
                matches!(
                    *id,
                    "serve_detector"
                        | "touch_detector"
                        | "net_detector"
                        | "sand_detector"
                        | "under_net_detector"
                        | "ball_hold_detector"
                        | "rallies"
                        | "players"
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            first_phase_stages,
            [
                "serve_detector",
                "touch_detector",
                "net_detector",
                "sand_detector",
                "under_net_detector",
                "ball_hold_detector",
                "rallies",
                "players"
            ]
        );
    }
    assert!(stage_start(&rows[0], "ball") <= stage_start(&rows[1], "ball"));
    let detector_finished = rows[0]["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stage| stage["id"] == "players")
        .unwrap()["finished_ms"]
        .as_u64()
        .unwrap();
    let independent = independent_queues_requested(
        std::env::var("VOLLEY_INDEPENDENT_GPU_QUEUES")
            .ok()
            .as_deref(),
    );
    if independent {
        assert!(
            stage_start(&rows[1], "ball") < detector_finished,
            "Independent ball queue did not overlap RF-DETR"
        );
    } else {
        assert!(stage_start(&rows[1], "ball") >= detector_finished);
    }
    let elapsed =
        rows[1]["finished_ms"].as_u64().unwrap() - rows[0]["started_ms"].as_u64().unwrap();
    assert!(rows
        .iter()
        .all(|row| row["gpu_reused"] == false && row["result_reused"] == false));
    println!("BENCH independent={independent} elapsed_ms={elapsed} first_players_finished={detector_finished} second_ball_started={}", stage_start(&rows[1], "ball"));
    assert!(stage_start(&rows[1], "ball") < rows[0]["finished_ms"].as_u64().unwrap());
    for row in &rows {
        let progress = &row["rally_stage_progress"];
        assert!(progress["boxes"]["rallies_total"].as_u64().unwrap() > 0);
        assert!(
            progress["boxes"]["started_ms"].as_u64().unwrap()
                < progress["detector_finished_ms"].as_u64().unwrap()
        );
    }
    assert_eq!(rows[0]["profile"]["gpu"]["parallel_rally_poses"], false);
    assert_eq!(rows[1]["profile"]["gpu"]["parallel_rally_poses"], false);
    assert_eq!(rows[0]["profile"]["gpu"]["pose_stride"], 1);
    assert_eq!(rows[1]["profile"]["gpu"]["pose_stride"], 1);
    assert_ne!(
        rows[0]["phase1_checkpoint_key"],
        rows[1]["phase1_checkpoint_key"]
    );
    assert_ne!(rows[0]["analysis_id"], rows[1]["analysis_id"]);
    assert_ne!(rows[0]["postprocessing_id"], rows[1]["postprocessing_id"]);
    for (row, video) in rows.iter().zip(videos) {
        for model in ["ball", "players"] {
            let job = row["gpu_jobs"][model].as_str().unwrap();
            let file = base
                .join("projects")
                .join(project_id)
                .join("native_gpu_runs")
                .join(job)
                .join("manifest.json");
            let manifest: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(manifest["video"], video);
        }
    }
    println!("PROJECT STAGE HANDOFF: shared profile, checkpoints, artifacts and overlapping video execution with an ordered GPU handoff");
}

fn write_test_court(base: &Path, project_id: &str, video: &str, geometry: &Value) {
    let dir = base.join("projects").join(project_id).join("video_edits");
    fs::create_dir_all(&dir).unwrap();
    let name = format!("{:x}.json", Sha256::digest(video.as_bytes()));
    storage::write_json_atomic(
        &dir.join(name),
        &json!({"schema":"volley-video-edit/1","project_id":project_id,"video":video,
            "trim_start_sec":0.0,"trim_end_sec":null,"court":geometry["court"],
            "net":geometry["net"],"geometry_source":"manual"}),
    )
    .unwrap();
}

#[tokio::test]
async fn start_queues_before_source_validation_and_records_validation_failure() {
    let base = std::env::temp_dir().join(format!("studio-queue-{}", Uuid::new_v4()));
    let project_id = "abc123def456";
    fs::create_dir_all(base.join("projects").join(project_id)).unwrap();
    storage::write_json_atomic(
        &base.join("projects/projects.json"),
        &json!({
            "projects":[{"id":project_id,"videos":["missing.mp4","unmarked.mp4"]}]
        }),
    )
    .unwrap();
    let state = Arc::new(AppState {
        repository_root: base.clone(),
        data_root: base.clone(),
        writes_enabled: true,
        analysis_write_lease: None,
        montage: std::sync::Arc::new(crate::montage::MontageManager::new()),
        preparation: std::sync::Arc::new(crate::preparation::PreparationManager::new()),
        preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        quick_reel: std::sync::Arc::new(crate::quick_reel::QuickReelManager::new()),
        inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        full_inference: std::sync::Arc::new(crate::inference_full::FullInferenceManager::new()),
    });
    let uploads = base.join("uploads/project_sources");
    fs::create_dir_all(&uploads).unwrap();
    let source = uploads.join("missing.mp4");
    assert!(std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=size=128x128:rate=30",
            "-t",
            "0.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p"
        ])
        .arg(&source)
        .status()
        .unwrap()
        .success());
    let source_bytes = fs::read(&source).unwrap();
    fs::copy(&source, uploads.join("unmarked.mp4")).unwrap();
    let request = || {
        serde_json::from_value::<StartRequest>(json!({
            "project_id":project_id,"video":"missing.mp4","mode":"gpu",
            "client_request_id":"12345678901234567890123456789012"
        }))
        .unwrap()
    };
    for mode in ["gpu", "full", "post"] {
        let unmarked: StartRequest = serde_json::from_value(json!({
            "project_id":project_id,"video":"missing.mp4","mode":mode,
            "source_analysis_id":if mode == "post" {Some("a".repeat(32))} else {None}
        }))
        .unwrap();
        let error = start(State(state.clone()), HeaderMap::new(), Json(unmarked))
            .await
            .unwrap_err();
        assert!(
            reason(error).contains("размет"),
            "missing court must be rejected"
        );
    }
    write_test_court(
        &base,
        project_id,
        "missing.mp4",
        &json!({"court":[],"net":[[0.1,0.5],[0.9,0.5]]}),
    );
    let error = start(State(state.clone()), HeaderMap::new(), Json(request()))
        .await
        .unwrap_err();
    assert!(reason(error).contains("размет"));
    write_test_court(
        &base,
        project_id,
        "missing.mp4",
        &json!({"court":[[0.1,0.2],[0.9,0.2],[0.9,0.8],[0.1,0.8]],"net":null}),
    );
    let queue: StartRequest = serde_json::from_value(json!({
        "project_id":project_id,"video":"missing.mp4","mode":"full",
        "video_profiles":{"missing.mp4":{"gpu":{},"post":{}},"unmarked.mp4":{"gpu":{},"post":{}}}
    }))
    .unwrap();
    let error = start_project(State(state.clone()), HeaderMap::new(), Json(queue))
        .await
        .unwrap_err();
    assert!(reason(error).contains("unmarked.mp4"));
    assert!(!base
        .join("projects")
        .join(project_id)
        .join("native_studio_pipelines")
        .exists());
    let Json(queued) = start(State(state.clone()), HeaderMap::new(), Json(request()))
        .await
        .unwrap();
    assert_eq!(queued["status"], "queued");
    assert!(
        matches!(
            project_guard::write_guard(&state, project_id),
            Err((axum::http::StatusCode::CONFLICT, _))
        ),
        "queued analysis must hold the project lock"
    );
    fs::remove_file(&source).unwrap();
    let Json(recovered) = start(State(state.clone()), HeaderMap::new(), Json(request()))
        .await
        .unwrap();
    assert_eq!(recovered["id"], queued["id"]);
    assert_eq!(recovered["recovered"], true);
    let path = base
        .join("projects")
        .join(project_id)
        .join("native_studio_pipelines")
        .join(queued["id"].as_str().unwrap())
        .join("status.json");
    assert_eq!(read(&path).unwrap()["status"], "queued");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while has_active().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        project_guard::write_guard(&state, project_id).is_ok(),
        "lock must be released after failure"
    );
    let failed = read(&path).unwrap();
    assert_eq!(failed["status"], "failed");
    assert!(failed["error"].as_str().is_some_and(|s| !s.is_empty()));
    let events = fs::read_to_string(path.with_file_name("events.jsonl")).unwrap();
    assert!(events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .any(
            |event| event["kind"] == "stage_start" && event["stage"] == "Проверка исходного видео"
        ));
    let mut legacy = failed.clone();
    for key in ["interpolate_players", "interpolate_pose"] {
        legacy["profile"]["post"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        legacy["profile"]["gpu"][key] = json!(true);
    }
    storage::write_json_atomic(&path, &legacy).unwrap();
    let Json(recovered) = start(State(state.clone()), HeaderMap::new(), Json(request()))
        .await
        .unwrap();
    assert_eq!(recovered["id"], queued["id"]);
    assert_eq!(recovered["recovered"], true);
    let mut different = request();
    different.post.interpolate_pose = false;
    assert!(
        start(State(state.clone()), HeaderMap::new(), Json(different))
            .await
            .is_err()
    );
    let mut unowned = request();
    unowned.video = "unowned.mp4".into();
    unowned.client_request_id = None;
    assert!(start(State(state.clone()), HeaderMap::new(), Json(unowned))
        .await
        .is_err());
    fs::write(&source, &source_bytes).unwrap();
    let mut cancellation_request = request();
    cancellation_request.client_request_id = None;
    let Json(new_job) = start(
        State(state.clone()),
        HeaderMap::new(),
        Json(cancellation_request),
    )
    .await
    .unwrap();
    fs::remove_file(&source).unwrap();
    assert!(matches!(
        project_guard::write_guard(&state, project_id),
        Err((axum::http::StatusCode::CONFLICT, _))
    ));
    let cancelled_id = new_job["id"].as_str().unwrap().to_owned();
    let cancelled_path = base
        .join("projects")
        .join(project_id)
        .join("native_studio_pipelines")
        .join(&cancelled_id)
        .join("status.json");
    fs::write(&cancelled_path, b"{").unwrap();
    let Json(ack) = cancel(
        State(state.clone()),
        HeaderMap::new(),
        Json(CancelRequest {
            project_id: project_id.into(),
            id: cancelled_id,
        }),
    )
    .await
    .unwrap();
    assert_eq!(ack["cancel_requested"], true);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while has_active().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(read(&cancelled_path).unwrap()["status"], "cancelled");
    assert!(
        project_guard::write_guard(&state, project_id).is_ok(),
        "lock must be released after cancellation"
    );
    fs::remove_dir_all(base).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn shared_gpu_is_primary_and_retains_explicit_rollback() {
    use crate::pose_inference::PoseInputMode::{Photo, Video};
    assert!(shared_primary_requested(None, 9, true, Photo));
    assert!(shared_primary_requested(None, 9, false, Video));
    assert!(shared_primary_requested(Some("1"), 9, true, Photo));
    assert!(shared_primary_requested(Some("true"), 9, true, Photo));
    for override_value in ["0", "false", "legacy", "invalid"] {
        assert!(!shared_primary_requested(
            Some(override_value),
            9,
            true,
            Photo
        ));
    }
    assert!(!shared_primary_requested(None, 1, true, Photo));
    assert!(!shared_primary_requested(None, 3, true, Photo));
    assert!(!shared_primary_requested(None, 9, true, Video));
    assert!(!shared_primary_requested(Some("1"), 9, true, Video));
}
#[cfg(any(unix, windows))]
#[test]
fn original_resolution_pose_is_default_on_supported_primary_frames() {
    assert!(shared_native_pose_supported(true, 1920, 1080));
    assert!(shared_native_pose_supported(true, 2560, 1440));
    assert!(shared_native_pose_supported(true, 3840, 2160));
    assert!(!shared_native_pose_supported(false, 1920, 1080));
    assert!(!shared_native_pose_supported(true, 0, 1080));
    assert!(!shared_native_pose_supported(true, 7680, 4320));
}

#[test]
fn completed_pipeline_status_over_32_kib_is_readable() {
    let dir = std::env::temp_dir().join(format!("studio-status-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let detected = vec![json!({"start": 1.1, "end": 2.2, "confidence": 0.8}); 1_000];
    let expected = json!({"schema": SCHEMA, "status": "complete",
        "gpu_rally_mask": {"detected": detected}});
    save(&path, &expected).unwrap();
    assert!(fs::metadata(&path).unwrap().len() > 32 * 1024);
    assert_eq!(read(&path).unwrap(), expected);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn joint_progress_distinguishes_cache_replay_from_inference() {
    let dir = std::env::temp_dir().join(format!("studio-cache-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let mut status = json!({});
    joint_progress(&path, &mut status, true, 0.0, 0, 900).unwrap();
    assert_eq!(status["stage_id"], "ball_cache");
    assert!(status["stages"][0]["frames_processed"].is_null());
    let mut fallback = status.clone();
    joint_progress(&path, &mut status, true, 0.399999, 900, 900).unwrap();
    assert_eq!(status["stage_id"], "ball_stabilizer");
    assert!(!fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .contains("GPU · VBallNet"));
    joint_progress(&path, &mut fallback, true, 0.04, 90, 900).unwrap();
    assert_eq!(fallback["stage_id"], "ball");
    assert_eq!(fallback["stages"][1]["frames_processed"], 90);
    let mut fresh = json!({});
    joint_progress(&path, &mut fresh, false, 0.0, 0, 900).unwrap();
    assert_eq!(fresh["stage_id"], "ball");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn progress_records_stage_transitions_for_history() {
    let dir = std::env::temp_dir().join(format!("studio-history-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let mut status = json!({"stage":"В очереди"});
    progress(&path, &mut status, "GPU", 1.0).unwrap();
    let log = fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
    let records: Vec<Value> = log
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["kind"], "stage_start");
    assert_eq!(records[0]["stage"], "GPU");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn consecutive_gpu_progress_updates_keep_one_stage_per_real_pass() {
    let dir = std::env::temp_dir().join(format!("studio-gpu-stages-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let mut status = json!({"stage":"В очереди"});
    progress(&path, &mut status, "Проверка исходного видео", 0.0).unwrap();
    progress(&path, &mut status, "Проверка исходного видео", 8.0).unwrap();
    progress(
        &path,
        &mut status,
        "GPU · VBallNet: траектория мяча и розыгрыши",
        8.0,
    )
    .unwrap();
    progress(
        &path,
        &mut status,
        "GPU · VBallNet: траектория мяча и розыгрыши",
        36.8,
    )
    .unwrap();
    progress(
        &path,
        &mut status,
        "GPU · RF-DETR + RTMPose: игровые интервалы",
        36.9,
    )
    .unwrap();
    progress(
        &path,
        &mut status,
        "GPU · RF-DETR + RTMPose: игровые интервалы",
        80.0,
    )
    .unwrap();
    let stages = status["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 3);
    assert_eq!(stages[0]["name"], "Проверка исходного видео");
    assert_eq!(stages[1]["name"], "GPU · VBallNet");
    assert_eq!(stages[2]["name"], "GPU · RF-DETR + RTMPose");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_primary_rallies_keep_gpu_boundaries_and_reject_other_sources() {
    let status = json!({"original_source":{"sha256":"original"},
        "analysis_range":null});
    let evidence = json!({
        "schema":"volley-primary-rally-mask-evidence/1",
        "ball_job_id":"ball-job-123",
        "original_source":{"sha256":"original"},
        "analysis_range":null,
        "selected_frames":400,
        "mask":{
            "schema":"volley-primary-rally-mask/1",
            "source_frame_count":600,
            "merged":[[12,161],[320,469]],
            "selected_frames":400,
            "movement_filter_version":"stationary_ball_min_rally_5s_v3",
            "min_rally_seconds":5.0,
            "fallback_reason":null
        }
    });
    let bytes = serde_json::to_vec(&evidence).unwrap();
    let (scope, mask) = parse_primary_rally_scope(&bytes, "ball-job-123", &status).unwrap();
    assert_eq!(scope.intervals, vec![(12, 161), (320, 469)]);
    assert_eq!(scope.source_frames, 600);
    assert_eq!(
        cpu_touches::align_primary_intervals(&[(12, 33), (90, 99)], 100, 99).unwrap(),
        [(12, 33), (90, 98)]
    );
    assert!(cpu_touches::align_primary_intervals(&[(12, 33)], 120, 99).is_err());
    assert_eq!(scope.ball_job_id, "ball-job-123");
    assert_eq!(scope.sha256, format!("{:x}", Sha256::digest(&bytes)));
    assert_eq!(mask["merged"], json!([[12, 161], [320, 469]]));
    let mut padded = evidence.clone();
    padded["mask"]["rally_intervals"] = json!([[0, 176], [305, 484]]);
    let (padded_scope, _) = parse_primary_rally_scope(
        &serde_json::to_vec(&padded).unwrap(),
        "ball-job-123",
        &status,
    )
    .unwrap();
    assert_eq!(padded_scope.intervals, vec![(0, 176), (305, 484)]);
    assert!(parse_primary_rally_scope(&bytes, "other-job", &status).is_err());
    let mut altered = evidence.clone();
    altered["mask"]["merged"] = json!([[320, 469], [12, 161]]);
    assert!(parse_primary_rally_scope(
        &serde_json::to_vec(&altered).unwrap(),
        "ball-job-123",
        &status
    )
    .is_err());
    let mut short = evidence.clone();
    short["mask"]["merged"] = json!([[12, 160], [320, 469]]);
    assert!(parse_primary_rally_scope(
        &serde_json::to_vec(&short).unwrap(),
        "ball-job-123",
        &status
    )
    .is_err());
    let mut old = evidence.clone();
    old["mask"]["movement_filter_version"] = json!("stationary_ball_v1");
    assert!(
        parse_primary_rally_scope(&serde_json::to_vec(&old).unwrap(), "ball-job-123", &status)
            .is_err()
    );
    let mut foreign = status.clone();
    foreign["original_source"] = json!({"sha256":"different"});
    assert!(parse_primary_rally_scope(&bytes, "ball-job-123", &foreign).is_err());
}

#[test]
fn touch_count_regression_saved_mask_excludes_rejected_rallies_and_legacy_total() {
    let dir = std::env::temp_dir().join(format!("studio-touch-count-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let saved = json!({
        "touch_detector_count":1202,
        "gpu_rally_mask":{
            "schema":"volley-primary-rally-mask/1",
            "merged":[[100,200],[400,500]],
            "rally_intervals":[[85,215],[385,515]],
            "gameplay_contact_filter_applied":true,
            "gameplay_contact_filter_version":"serve_plus_two_non_surface_breaks_v1",
            "gameplay_contact_counts":[[100,200,5],[250,350,2],[400,500,7]]
        }
    });
    save(&path, &saved).unwrap();
    let result = read(&path).unwrap();
    assert_eq!(result["touch_detector_count"], 12);
    assert_eq!(
        history_row(&path, "run", &result)["touch_detector_count"],
        12
    );
    assert_eq!(result["gpu_rally_mask"], saved["gpu_rally_mask"]);
    let unchanged: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(unchanged, saved);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn history_row_preserves_published_rally_count() {
    let path = std::env::temp_dir().join(format!("studio-history-{}", Uuid::new_v4()));
    for count in [json!(0), json!(67), Value::Null] {
        let status = json!({"status":"complete","rallies_published":count});
        assert_eq!(
            history_row(&path, "run", &status)["rallies_published"],
            count
        );
    }
}

#[test]
fn touch_count_regression_unverified_legacy_and_uncalibrated_scope() {
    let mask = json!({
        "schema":"volley-primary-rally-mask/1",
        "merged":[[100,200],[400,500]],
        "rally_intervals":[[85,215],[385,515]],
        "gameplay_contact_filter_applied":false
    });
    let mut old = json!({"schema":SCHEMA,"touch_detector_count":1202,"gpu_rally_mask":mask});
    normalize_rally_touch_count(&mut old);
    assert!(old["touch_detector_count"].is_null());
    let count = cpu_touches::confirmed_rally_touch_count(
        &mask,
        [
            -1, 85, 99, 100, 150, 200, 201, 215, 250, 385, 400, 500, 501, 515,
        ]
        .into_iter(),
    )
    .unwrap();
    assert_eq!(count, 5);
    set_rally_touch_count(&mut old, count);
    normalize_rally_touch_count(&mut old);
    assert_eq!(old["touch_detector_count"], 5);
    let mut reused = json!({"schema":SCHEMA,"gpu_rally_mask":mask});
    copy_rally_touch_count(&mut reused, &old);
    normalize_rally_touch_count(&mut reused);
    assert_eq!(reused["touch_detector_count"], 5);
    let mut malformed = mask.clone();
    malformed["merged"] = json!([[100, 200], [200, 300]]);
    assert!(cpu_touches::confirmed_rally_touch_count(&malformed, [200].into_iter()).is_err());
}

#[test]
fn touch_count_regression_saved_counts_are_complete_and_unambiguous() {
    let mut mask = json!({
        "schema":"volley-primary-rally-mask/1",
        "merged":[[100,200],[400,500]],
        "gameplay_contact_filter_applied":true,
        "gameplay_contact_filter_version":"serve_plus_two_non_surface_breaks_v1",
        "gameplay_contact_counts":[[100,200,5],[250,350,2]]
    });
    assert!(cpu_touches::saved_rally_touch_count(&mask).is_none());
    assert!(cpu_touches::confirmed_rally_touch_count(&mask, [100, 250, 400].into_iter()).is_err());
    mask["gameplay_contact_counts"] = json!([[100, 200, 5], [100, 200, 7], [400, 500, 7]]);
    assert!(cpu_touches::saved_rally_touch_count(&mask).is_none());
    mask["gameplay_contact_counts"] = json!([[100, 200, 5], [400, 500, 7], [250, 350, 2]]);
    assert_eq!(
        cpu_touches::confirmed_rally_touch_count(&mask, [1, 250, 300, 550].into_iter()).unwrap(),
        12
    );
}

#[test]
fn primary_rally_mask_reuse_skips_detector_progress() {
    let dir = std::env::temp_dir().join(format!("studio-rally-hit-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let mut status = json!({"reused_stages":{"rallies":true}});
    joint_progress(&path, &mut status, true, 0.0, 0, 900).unwrap();
    let mask = json!({"detected":[[50,100]],"merged":[[50,100]],"selected_frames":51});
    publish_primary_rally_mask(&path, &mut status, &mask, 900).unwrap();
    joint_progress(&path, &mut status, true, 0.4, 0, 51).unwrap();
    assert_eq!(status["gpu_rally_mask"], mask);
    assert_eq!(status["stages"].as_array().unwrap().len(), 2);
    assert_eq!(status["stage_id"], "players");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn primary_rally_mask_is_logged_before_person_inference() {
    let dir = std::env::temp_dir().join(format!("studio-rally-log-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let mut status = json!({"stage":"В очереди"});
    progress_with_frames(
        &path,
        &mut status,
        "GPU · VBallNet: траектория мяча и розыгрыши",
        36.8,
        Some((900, 900)),
    )
    .unwrap();
    let mask = json!({
        "detected":[[50, 100], [500, 550]],
        "merged":[[50, 100], [500, 550]],
        "selected":[[20, 130], [470, 580]],
        "selected_frames":222,
        "fallback_reason":null
    });
    publish_primary_rally_mask(&path, &mut status, &mask, 900).unwrap();
    assert_eq!(read(&path).unwrap()["gpu_rally_mask"], mask);
    assert_eq!(status["stage"], "Поиск розыгрышей");
    assert_eq!(status["stages"][1]["frames_processed"], 900);
    assert_eq!(status["stages"][1]["frames_total"], 900);
    let log_before_players = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(log_before_players.contains("выбранных кадров=222/900"));
    assert!(log_before_players.contains("доля для RF-DETR=24.7%"));
    assert!(!log_before_players.contains("GPU · RF-DETR"));
    progress_with_frames(
        &path,
        &mut status,
        "GPU · RF-DETR + RTMPose: игровые интервалы",
        36.8,
        Some((0, 222)),
    )
    .unwrap();
    let entries: Vec<Value> = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0]["stage"], "GPU · VBallNet");
    assert_eq!(entries[1]["stage"], "Поиск розыгрышей");
    assert_eq!(entries[1]["kind"], "stage_start");
    assert_eq!(entries[2]["stage"], "Поиск розыгрышей");
    assert_eq!(entries[2]["level"], "success");
    assert_eq!(entries[3]["stage"], "GPU · RF-DETR + RTMPose");
    assert!(status["stages"][1]["finished_ms"].is_number());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn primary_rally_mask_reports_zero_selected_frames_on_fallback() {
    let dir = std::env::temp_dir().join(format!("studio-rally-fallback-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("status.json");
    let mut status = json!({"stage":"GPU · VBallNet"});
    let mask = json!({
        "detected":[], "merged":[], "selected_frames":0,
        "fallback_reason":"insufficient_ball_observations"
    });
    publish_primary_rally_mask(&path, &mut status, &mask, 600).unwrap();
    let log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(log.contains("fallback=insufficient_ball_observations"));
    assert!(log.contains("доля для RF-DETR=0.0%"));
    assert_eq!(read(&path).unwrap()["gpu_rally_mask"], mask);
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn eta_uses_matching_stage_durations_not_global_percent() {
    let now = 200_000;
    let current = json!({"mode":"post","video":"match.mp4","gpu_reused":true,
        "stages":[{"name":"Постобработка · физические касания","started_ms":180_000}],
        "stage_samples":[]});
    let history = json!({"runs":[
        {"status":"complete","mode":"post","video":"match.mp4","gpu_reused":true,
         "stages":[{"name":"Постобработка · Track ID","duration_ms":30000},
            {"name":"Постобработка · физические касания","duration_ms":80000},
            {"name":"Постобработка · автоматическая привязка игроков","duration_ms":10000}]},
        {"status":"complete","mode":"gpu","video":"match.mp4","gpu_reused":false,
         "stages":[{"name":"Постобработка · физические касания","duration_ms":500}]}
    ]});
    assert_eq!(stage_aware_remaining(&current, &history, now), Some(70_000));
    let other = json!({"mode":"post","video":"other.mp4","gpu_reused":true,
        "stages":[{"name":"Постобработка · физические касания","started_ms":180_000}]});
    assert_eq!(stage_aware_remaining(&other, &history, now), None);
}

#[test]
fn reid_eta_includes_tail_and_does_not_collapse_on_overrun() {
    let row = json!({"status":"running","stage_id":"identity","mode":"full","video":"match.mp4",
        "gpu_reused":true,"queue_weight_sec":100.0,"progress_percent":98.0,
        "stages":[{"name":"ReID","id":"identity","started_ms":1000}]});
    let history = json!({"runs":[{"status":"complete","mode":"full","video":"match.mp4",
        "gpu_reused":true,"stages":[{"name":"ReID","duration_ms":120000},
        {"name":"material","duration_ms":7000}]}]});
    assert_eq!(stage_aware_remaining(&row, &history, 61000), Some(67000));
    assert!(stage_aware_remaining(&row, &history, 181000).unwrap() >= 67000);
    assert_eq!(
        queue_reid_remaining(std::slice::from_ref(&row), &history, 61000, Some(1000)),
        Some(67000)
    );
    let pending = json!({"status":"queued","queue_weight_sec":100.0,"progress_percent":0.0});
    assert!(queue_reid_remaining(&[row, pending], &history, 61000, Some(90000)).unwrap() > 150000);
}

#[test]
fn interpolation_profile_migrates_legacy_and_prefers_explicit_cpu_values() {
    for (input, players, pose) in [
        (
            json!({"gpu":{"interpolate_players":false,"interpolate_pose":false}}),
            false,
            false,
        ),
        (
            json!({"gpu":{"interpolate_players":false,"interpolate_pose":false},
                "post":{"interpolate_players":true}}),
            true,
            false,
        ),
        (
            json!({"post":{"interpolate_players":false,"interpolate_pose":true}}),
            false,
            true,
        ),
        (json!({}), true, true),
    ] {
        let mut input = input;
        input["project_id"] = json!("abc123def456");
        input["video"] = json!("match.mp4");
        let request: StartRequest = serde_json::from_value(input).unwrap();
        let output = json!(request);
        assert_eq!(output["post"]["interpolate_players"], players);
        assert_eq!(output["post"]["interpolate_pose"], pose);
        assert!(output["gpu"].get("interpolate_players").is_none());
        assert!(output["gpu"].get("interpolate_pose").is_none());
    }
}

#[test]
fn new_post_requests_have_one_touch_algorithm_without_rewriting_saved_legacy() {
    let base = json!({"project_id":"abc123def456","video":"match.mp4"});
    let fresh: StartRequest = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(fresh.post.touches.algorithm, TouchAlgorithm::BallTrajectory);
    assert!(!fresh.post.touches.require_pose);

    let mut partial = base.clone();
    partial["post"] = json!({"touches":{"threshold":0.62}});
    let active: StartRequest = serde_json::from_value(partial).unwrap();
    assert_eq!(
        active.post.touches.algorithm,
        TouchAlgorithm::BallTrajectory
    );
    assert_eq!(active.post.touches.threshold, 0.62);
    assert!(!active.post.touches.require_pose);

    for algorithm in ["legacy", "pose_motion"] {
        let request: StartRequest = serde_json::from_value(json!({
            "project_id":"abc123def456","video":"match.mp4",
            "post":{"touches":{"algorithm":algorithm,"require_pose":true}}
        }))
        .unwrap();
        assert_eq!(
            request.post.touches.algorithm,
            TouchAlgorithm::BallTrajectory
        );
        assert!(!request.post.touches.require_pose);
    }
    let (_, archived) =
        decode_profiles(json!({}), json!({"touches":{"algorithm":"legacy"}})).unwrap();
    assert_eq!(archived.touches.algorithm, TouchAlgorithm::Legacy);
}
#[test]
fn interpolation_profiles_reject_invalid_flags_and_unknown_fields() {
    for fields in [
        json!({"gpu":{"interpolate_pose":"false"}}),
        json!({"post":{"interpolate_players":null}}),
        json!({"post":{"interpolate_pose":0}}),
        json!({"gpu":{"unknown":true}}),
        json!({"post":{"unknown":true}}),
        json!({"unknown":true}),
    ] {
        let mut fields = fields;
        fields["project_id"] = json!("abc123def456");
        fields["video"] = json!("match.mp4");
        assert!(serde_json::from_value::<StartRequest>(fields).is_err());
    }
}

#[test]
fn cpu_interpolation_options_default_on_and_remain_independent() {
    let original = PostProfile::default();
    assert!(original.interpolate_players);
    assert!(original.interpolate_pose);
    let changed: PostProfile = serde_json::from_value(json!({
        "interpolate_players":false,"interpolate_pose":true
    }))
    .unwrap();
    assert!(!changed.interpolate_players);
    assert!(changed.interpolate_pose);
    let other: PostProfile = serde_json::from_value(json!({
        "interpolate_players":true,"interpolate_pose":false
    }))
    .unwrap();
    assert!(other.interpolate_players);
    assert!(!other.interpolate_pose);
}

#[test]
fn large_detector_profile_is_distinct_from_medium() {
    let input = json!({"project_id":"project","video":"video.mp4"});
    let medium: StartRequest = serde_json::from_value(input.clone()).unwrap();
    let mut large_input = input;
    large_input["gpu"] = json!({"person_detector":"rfdetr-large"});
    let large: StartRequest = serde_json::from_value(large_input).unwrap();
    let saved = json!({
        "schema":SCHEMA,"project_id":medium.project_id,"video":medium.video,
        "gpu_model_stack":RFDETR_GPU_MODEL_STACK,"profile":{"gpu":medium.gpu}
    });
    assert!(compatible_version(&saved, &medium, &Value::Null));
    let mut previous = saved.clone();
    previous["profile"]["gpu"]["parallel_rally_poses"] = json!(false);
    assert!(compatible_version(&previous, &medium, &Value::Null));
    assert!(!compatible_version(&saved, &large, &Value::Null));
}

#[test]
fn gpu_defaults_match_person_detector_frame_sampling() {
    let profile = GpuProfile::default();
    assert_eq!(
        profile.pose_stride,
        volley_inference::person::PERSON_SAMPLE_PERIOD_FRAMES
    );
    assert_eq!(
        profile.pose_mode,
        crate::pose_inference::PoseInputMode::Photo
    );
}

#[test]
fn primary_rally_gpu_settings_are_validated_versioned_and_defaulted() {
    let identity = json!({"bytes":1234,"mtime_ns":5678});
    let mut request: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    assert_eq!(request.gpu.primary_rallies.min_trajectory_seconds, 1.5);
    assert_eq!(request.gpu.primary_rallies.merge_gap_seconds, 4.0);
    assert_eq!(request.gpu.primary_rallies.camera_return_seconds, 2.0);
    assert_eq!(request.gpu.primary_rallies.stationary_ball_ms, 1000);
    assert_eq!(request.gpu.primary_rallies.padding_before_ms, 500);
    assert_eq!(request.gpu.primary_rallies.padding_after_ms, 500);
    let saved = json!({
        "schema":SCHEMA,
        "gpu_model_stack":requested_gpu_model_stack(request.gpu.person_detector),
        "project_id":request.project_id,
        "video":request.video,
        "profile":{"gpu":request.gpu},
        "source_identity":identity
    });
    assert!(compatible_version(&saved, &request, &identity));

    request.gpu.primary_rallies.min_trajectory_seconds = 2.5;
    assert!(!compatible_version(&saved, &request, &identity));
    request.gpu.primary_rallies.min_trajectory_seconds = 1.5;
    request.gpu.primary_rallies.merge_gap_seconds = 2.0;
    assert!(!compatible_version(&saved, &request, &identity));
    request.gpu.primary_rallies.merge_gap_seconds = 4.0;
    request.gpu.primary_rallies.camera_return_seconds = 1.0;
    assert!(!compatible_version(&saved, &request, &identity));
    request.gpu.primary_rallies.camera_return_seconds = 2.0;
    request.gpu.primary_rallies.stationary_ball_ms = 1500;
    assert!(!compatible_version(&saved, &request, &identity));
    request.gpu.primary_rallies.stationary_ball_ms = 1000;
    request.gpu.primary_rallies.padding_before_ms = 750;
    assert!(!compatible_version(&saved, &request, &identity));
    request.gpu.primary_rallies.padding_before_ms = 500;
    request.gpu.primary_rallies.padding_after_ms = 0;
    assert!(!compatible_version(&saved, &request, &identity));
    for invalid in [
        json!({"camera_return_seconds":-0.1}),
        json!({"camera_return_seconds":10.1}),
        json!({"padding_before_ms":60001}),
        json!({"padding_after_ms":-1}),
        json!({"min_trajectory_seconds":0.0,"merge_gap_seconds":4.0}),
        json!({"min_trajectory_seconds":1.5,"merge_gap_seconds":65.0}),
        json!({"min_trajectory_seconds":"x","merge_gap_seconds":4.0}),
        json!({"min_trajectory_seconds":1.5,"merge_gap_seconds":4.0,"unknown":true}),
    ] {
        assert!(serde_json::from_value::<StartRequest>(json!({
            "project_id":"abc123def456","video":"match.mp4",
            "gpu":{"primary_rallies":invalid}
        }))
        .is_err());
    }
}

#[test]
fn configurable_pose_sampling_changes_gpu_profile_and_evidence_identity() {
    let identity = json!({"bytes":1234,"mtime_ns":5678});
    let mut request: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    let saved = json!({
        "schema":SCHEMA,"gpu_model_stack":requested_gpu_model_stack(request.gpu.person_detector),
        "project_id":request.project_id,"video":request.video,
        "profile":{"gpu":request.gpu},"source_identity":identity
    });
    let default_sampling = request.gpu.pose_sampling();
    assert_eq!(default_sampling.touch_stride, 1);
    assert_eq!(default_sampling.background_stride, 10);
    assert!(compatible_version(&saved, &request, &identity));
    request.gpu.touch_pose_stride = 2;
    assert!(!compatible_version(&saved, &request, &identity));
    let contract =
        cpu_retrack::pose_sampling_contract(Default::default(), request.gpu.pose_sampling());
    assert_eq!(contract["touch_period_frames"], 1);
    request.gpu.touch_pose_stride = 1;
    request.gpu.background_pose_stride = 15;
    assert!(!compatible_version(&saved, &request, &identity));
    let contract =
        cpu_retrack::pose_sampling_contract(Default::default(), request.gpu.pose_sampling());
    assert_eq!(contract["background_period_frames"], 15);
}

#[test]
fn shared_player_pose_stride_changes_gpu_cache_identity() {
    let identity = json!({"bytes":1234,"mtime_ns":5678});
    let mut request: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    let saved = json!({
        "schema":SCHEMA,
        "gpu_model_stack":requested_gpu_model_stack(request.gpu.person_detector),
        "project_id":request.project_id,
        "video":request.video,
        "profile":{"gpu":request.gpu},
        "source_identity":identity
    });
    assert!(compatible_version(&saved, &request, &identity));

    for step in [2, 3, 5, 9, 10, 30] {
        request.gpu.pose_stride = step;
        assert!(!compatible_version(&saved, &request, &identity));
    }
    request.gpu.pose_stride = 1;
    assert!(compatible_version(&saved, &request, &identity));
}

#[test]
fn cpu_player_interpolation_is_not_a_gpu_cache_key() {
    let identity = json!({"bytes":1234,"mtime_ns":5678});
    let mut request: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    let saved = json!({
        "schema":SCHEMA,
        "gpu_model_stack":requested_gpu_model_stack(request.gpu.person_detector),
        "project_id":request.project_id,
        "video":request.video,
        "profile":{"gpu":request.gpu},
        "source_identity":identity
    });
    assert!(compatible_version(&saved, &request, &identity));

    request.post.interpolate_players = false;
    assert!(compatible_version(&saved, &request, &identity));

    request.post.interpolate_pose = false;
    assert!(compatible_version(&saved, &request, &identity));
}

#[test]
fn gpu_pose_mode_distinguishes_video_from_sampled_photos() {
    use crate::pose_inference::PoseInputMode;
    let video: GpuProfile = serde_json::from_value(json!({
        "pose_mode":"video", "pose_stride":30
    }))
    .unwrap();
    assert_eq!(video.pose_mode, PoseInputMode::Video);
    assert_eq!(video.pose_mode.effective_stride(video.pose_stride), 1);
    let photos: GpuProfile = serde_json::from_value(json!({
        "pose_mode":"photo", "pose_stride":10
    }))
    .unwrap();
    assert_eq!(photos.pose_mode, PoseInputMode::Photo);
    assert_eq!(photos.pose_mode.effective_stride(photos.pose_stride), 10);
    assert!(serde_json::from_value::<GpuProfile>(json!({"pose_mode":"unknown"})).is_err());
    assert_eq!(serde_json::to_value(video).unwrap()["pose_mode"], "video");
}

#[test]
fn stage_frame_metrics_preserve_previous_stage_and_cap_counts() {
    let root = std::env::temp_dir().join(format!("volley-stage-frames-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("status.json");
    let mut status = json!({"stage":"В очереди","stages":[]});
    progress_with_frames(&path, &mut status, "GPU · VBallNet", 9.0, Some((25, 100))).unwrap();
    progress_with_frames(&path, &mut status, "GPU · VBallNet", 12.0, Some((140, 100))).unwrap();
    progress_with_frames(&path, &mut status, "GPU · RF-DETR", 50.0, Some((3, 20))).unwrap();
    assert_eq!(status["stages"][0]["frames_processed"], 100);
    assert_eq!(status["stages"][0]["frames_total"], 100);
    assert_eq!(status["stages"][0]["progress_percent"], 100.0);
    assert_eq!(status["stages"][1]["frames_processed"], 3);
    assert_eq!(status["stages"][1]["frames_total"], 20);
    assert_eq!(status["stages"][1]["progress_percent"], 15.0);
    assert_eq!(read(&path).unwrap()["stages"], status["stages"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tracking_progress_publishes_boxes_and_pose_before_final_track_stage() {
    use cpu_retrack::TrackingProgress;
    let root = std::env::temp_dir().join(format!("volley-track-progress-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("status.json");
    let mut status = json!({"stage":"В очереди","stages":[]});
    progress(&path, &mut status, "CPU · Связывание рамок игроков", 86.0).unwrap();
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::BoxesReady(12),
    )
    .unwrap();
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::PoseSelection,
    )
    .unwrap();
    assert_eq!(status["stage_id"], "pose");
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::PoseFrames {
            processed: 0,
            total: 40,
        },
    )
    .unwrap();
    assert_eq!(status["stage_id"], "pose");
    assert_eq!(status["player_tracking_stats"]["total_track_ids"], 12);
    assert!(status["player_tracking_stats"]["track_ids"].is_null());
    assert!(status["stages"][0]["finished_ms"].is_number());
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::PoseFrames {
            processed: 30,
            total: 40,
        },
    )
    .unwrap();
    assert_eq!(status["stages"][1]["frames_processed"], 30);
    assert_eq!(status["stages"][1]["progress_percent"], 75.0);
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::PoseFrames {
            processed: 40,
            total: 40,
        },
    )
    .unwrap();
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::FinalPass,
    )
    .unwrap();
    let saved = read(&path).unwrap();
    assert_eq!(saved["stage_id"], "tracking");
    assert_eq!(saved["stages"][1]["frames_processed"], 40);
    assert_eq!(
        saved["pose_frame_progress"],
        json!({"processed":40,"total":40,"basis":"stable_crop_frames_v1"})
    );
    tracking_progress(
        &path,
        &mut status,
        PipelineMode::Full,
        TrackingProgress::PoseCached(32),
    )
    .unwrap();
    let cached = read(&path).unwrap();
    assert_eq!(cached["stage_id"], "tracking");
    assert_eq!(
        cached["pose_frame_progress"],
        json!({"processed":32,"total":32,"basis":"stable_crop_frames_v1"})
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stage_modes_reject_unknown_values_and_default_to_full() {
    let request: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    assert_eq!(request.mode, PipelineMode::Full);
    assert!(request.mode.allows_gpu_execution());
    for mode in ["gpu", "post"] {
        let request: StartRequest = serde_json::from_value(json!({
            "project_id":"abc123def456", "video":"match.mp4", "mode":mode
        }))
        .unwrap();
        assert_eq!(request.mode.allows_gpu_execution(), mode == "gpu");
        assert_eq!(
            request.mode.label(),
            if mode == "gpu" {
                "Первичный GPU-анализ"
            } else {
                "CPU-постобработка"
            }
        );
    }
    assert!(serde_json::from_value::<StartRequest>(json!({
        "project_id":"abc123def456","video":"match.mp4","mode":"unknown"
    }))
    .is_err());
}

#[test]
fn profiles_have_golden_defaults_and_reject_invalid_cpu_thresholds() {
    let profile: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    assert_eq!(profile.gpu.stride, 9);
    assert!(profile.gpu.parallel_rally_poses);
    let sequential: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4",
        "gpu":{"parallel_rally_poses":false}
    }))
    .unwrap();
    assert!(!sequential.gpu.parallel_rally_poses);
    assert_eq!(json!(sequential.gpu)["parallel_rally_poses"], false);
    assert_eq!(profile.gpu.cpu_threads, 0);
    assert_eq!(profile.gpu.gpu_memory_limit_mb, 0);
    let manual: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4",
        "gpu":{"cpu_threads":12,"gpu_memory_limit_mb":4096}
    }))
    .unwrap();
    assert_eq!(manual.gpu.cpu_threads, 12);
    assert_eq!(manual.gpu.gpu_memory_limit_mb, 4096);
    assert_eq!(profile.post.auto_assign_threshold_percent, 65);
    assert_eq!(profile.post.reid_buffer_mib, None);
    assert_eq!(json!(profile.post)["reid_buffer_mib"], Value::Null);
    for value in [0, 512, 528, 4096] {
        let custom: StartRequest = serde_json::from_value(json!({
            "project_id":"abc123def456","video":"match.mp4",
            "post":{"reid_buffer_mib":value}
        }))
        .unwrap();
        assert_eq!(custom.post.reid_buffer_mib, Some(value));
    }
    for value in [json!(-1), json!(4097), json!(512.5), json!("512")] {
        assert!(serde_json::from_value::<StartRequest>(json!({
            "project_id":"abc123def456","video":"match.mp4",
            "post":{"reid_buffer_mib":value}
        }))
        .is_err());
    }
    assert_eq!(
        profile.post.reid_device,
        volley_inference::reid_openvino::ReidDevice::Auto
    );
    let manual: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4",
        "post":{"reid_device":"cpu"}
    }))
    .unwrap();
    assert_eq!(
        manual.post.reid_device,
        volley_inference::reid_openvino::ReidDevice::Cpu
    );
    assert!(serde_json::from_value::<StartRequest>(json!({
        "project_id":"abc123def456","video":"match.mp4",
        "post":{"reid_device":"invalid"}
    }))
    .is_err());
    let custom: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4",
        "post":{"auto_assign_threshold_percent":87}
    }))
    .unwrap();
    assert_eq!(custom.post.auto_assign_threshold_percent, 87);
    for threshold in [0, 100] {
        assert!(serde_json::from_value::<StartRequest>(json!({
            "project_id":"abc123def456","video":"match.mp4",
            "post":{"auto_assign_threshold_percent":threshold}
        }))
        .is_err());
    }
    assert_eq!(
        profile.post.tracking.max_gap_frames,
        volley_core::tracker::DEFAULT_PLAYER_MAX_GAP_FRAMES
    );
    assert_eq!(profile.post.touches.threshold, 0.48);
    assert_eq!(
        profile.post.touches.algorithm,
        TouchAlgorithm::BallTrajectory
    );
    assert_eq!(profile.post.rallies.min_rally_frames, 45);
    assert!(profile.post.tracking.validate().is_ok());
    assert!(profile.post.touches.validate().is_ok());
    assert!(profile.post.rallies.validate().is_ok());
    let bad: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4",
        "post":{"tracking":{
            "min_player_score":0.30,"nms_iou":0.88,"max_gap_frames":500,
            "min_assignment_score":0.48,"ambiguity_margin":0.11
        }}
    }))
    .unwrap();
    assert!(bad.post.tracking.validate().is_err());
}

#[test]
fn rally_default_requires_three_contacts_including_serve() {
    assert_eq!(PostProfile::default().rallies.min_touch_candidates, 3);
    let mut post = PostProfile::default();
    post.rallies.min_touch_candidates = 4;
    let profile = decode_start_profile(empty_profile(), json!(post)).unwrap();
    assert_eq!(profile.gpu.primary_rallies.min_touch_candidates, 4);
    assert_eq!(profile.post.rallies.min_touch_candidates, 4);
}
