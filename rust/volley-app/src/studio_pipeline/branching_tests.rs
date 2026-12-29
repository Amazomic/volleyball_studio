use super::*;

fn emit(project: &Path, directory: &str, id: &str, filename: &str, data: &Value) {
    let folder = project.join(directory).join(id);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(filename), b"example evidence").unwrap();
    storage::write_json_atomic(&folder.join("manifest.json"), data).unwrap();
}

#[tokio::test]
async fn gpu_settings_and_source_are_branch_keys_while_cpu_settings_are_subbranches() {
    let base = std::env::temp_dir().join(format!("studio-branches-{}", Uuid::new_v4()));
    fs::create_dir_all(&base).unwrap();
    let project_dir = base.join("projects").join("abc123def456");
    fs::create_dir_all(&project_dir).unwrap();
    storage::write_json_atomic(
        &base.join("projects").join("projects.json"),
        &json!({"schema":1,"projects":[{"id":"abc123def456","name":"Test",
            "videos":["match.mp4"]}]}),
    )
    .unwrap();
    let gpu_ball = "a".repeat(32);
    let gpu_players = "b".repeat(32);
    let analysis = "c".repeat(32);
    let replay = "d".repeat(32);
    let touch = "e".repeat(32);
    let rally = "f".repeat(32);
    let trajectory_id = "9".repeat(32);
    let identity = json!({"bytes":2048,"mtime_ns":123456789u64});
    let mut request: StartRequest = serde_json::from_value(json!({
        "project_id":"abc123def456","video":"match.mp4"
    }))
    .unwrap();
    // The historic fixture contains no RTMPose run, so its GPU profile
    // must explicitly disable the newly introduced pose stage.
    request.gpu.pose_enabled = false;
    let sha = "a".repeat(64);
    for (model, id) in [("ball", &gpu_ball), ("players", &gpu_players)] {
        emit(
            &project_dir,
            "native_gpu_runs",
            id,
            "detections.jsonl",
            &json!({
                "schema":"volley-native-gpu-model-detections/1",
                "status":"model_raw_detections_complete","job_id":id,
                "project_id":request.project_id,"video":request.video,
                "model":model,"stride":9,"source_identity":identity,
                "person_sampling_period_frames":request.gpu.pose_stride,
                "raw_candidates_only":true,"studio_gpu_run_complete":false,
                "file":"detections.jsonl","fps":30,
                "sha256":sha,
                "person_sampling_period_frames":request.gpu.pose_stride
            }),
        );
    }
    emit(
        &project_dir,
        "native_gpu_fusions",
        &analysis,
        "frames.jsonl",
        &json!({
            "schema":"volley-native-gpu-fusion/1",
            "state":"raw_candidates_fused","fusion_id":analysis,
            "project_id":request.project_id,"video":request.video,
            "sources":{"vballnet":{"job_id":gpu_ball,"sha256":sha},
                       "person_pose":{"job_id":gpu_players,"sha256":sha}},
            "source_identity":identity,"sha256":sha,"fps":30,
            "player_sampling_period_frames":request.gpu.pose_stride
        }),
    );
    let mut tracking_settings = request.post.tracking;
    tracking_settings.min_track_observations = cpu_retrack::confirmation_threshold(
        tracking_settings.min_track_observations,
        Some(request.gpu.pose_stride as u64),
    );
    emit(
        &project_dir,
        "native_cpu_replays",
        &replay,
        "tracked_frames.jsonl",
        &json!({
            "schema":"volley-native-cpu-tracking/1","state":"provisional_tracklets_rebuilt","replay_id":replay,
            "project_id":request.project_id,"video":request.video,
            "source_fusion_id":analysis,"source_fusion_sha256":sha,"ball_selection_policy":"vballnet_only_v1",
            "settings":tracking_settings,
            "interpolate_players":true,"interpolate_pose":true,
            "player_frame_scope_version":"primary_gpu_selected_intervals_v1",
            "player_frame_scope_ball_job_id":gpu_ball,"player_frame_scope_sha256":sha,
            "interpolated_positions_version":cpu_retrack::PLAYER_INTERPOLATION_VERSION,
            "track_association_version":cpu_retrack::TRACK_ASSOCIATION_VERSION,"sha256":sha
        }),
    );
    emit(
        &project_dir,
        "native_cpu_ball_stabilizer",
        &trajectory_id,
        "trajectory.jsonl",
        &json!({
            "schema":"volley-native-stabilized-ball-trajectory/1","state":"complete",
            "algorithm_version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "artifact_id":trajectory_id,"project_id":request.project_id,"video":request.video,
            "source_replay_id":replay,"source_replay_sha256":sha,
            "frames":100,"settings":request.post.ball_stabilizer,
            "file":"trajectory.jsonl","sha256":sha
        }),
    );
    emit(
        &project_dir,
        "native_cpu_touch_runs",
        &touch,
        "touch_candidates.jsonl",
        &json!({
            "schema":"volley-native-cpu-touch-proposals/1","state":"motion_gated_touch_proposals","touch_id":touch,
            "project_id":request.project_id,"video":request.video,
            "source_replay_id":replay,"method":"vballnet_touch_detector_v10","sha256":sha,
            "body_trajectory_intersection_required":false,
            "settings":cpu_touches::published_touch_settings(Some(request.post.touches)).unwrap(),
            "pose_classification_requested":true,
            "human_training_touch_sha256":format!("{:x}", Sha256::digest(b"[]")),
            "source_replay_sha256":sha,
            "ball_stabilizer":{
                "schema":"volley-ball-stabilizer/1",
                "version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
                "source_replay_sha256":sha,
                "source_replay_id":replay,
                "artifact_id":trajectory_id,
                "trajectory_file":"trajectory.jsonl",
                "trajectory_sha256":sha,
                "frames":100,
                "settings":request.post.ball_stabilizer
            },
            "automatic_action_prediction_method":volley_core::pose_classification::ACTION_PREDICTION_POLICY_VERSION,
            "initial_serve_attribution_version":crate::cpu_touches::INITIAL_SERVE_ATTRIBUTION_VERSION,
            "touch_side_attribution_version":crate::court_touch::TOUCH_SIDE_ATTRIBUTION_VERSION,
            "trajectory_detector_version":volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION,
            "ground_detector_version":volley_core::motion::GROUND_DETECTOR_VERSION,
            "terminal_net_return_version":volley_core::motion::TERMINAL_NET_RETURN_VERSION,
            "preliminary_rally_scope_version":"primary_gpu_rally_mask_v1",
            "preliminary_rally_settings":request.post.rallies,
            "primary_ball_job_id":gpu_ball,"primary_rally_mask_sha256":sha,
            "preliminary_rally_scope_applied":false,
            "ball_tracking_policy":crate::cpu_retrack::ball_track::LOCAL_POLICY,
            "leading_ball_rally_starts":[],"leading_ball_min_score":0.28
        }),
    );
    emit(
        &project_dir,
        "native_cpu_rallies",
        &rally,
        "rally_candidates.jsonl",
        &json!({
            "schema":"volley-native-cpu-rally-proposals/1","state":"provisional_rally_segments","rally_run_id":rally,
            "court_contact_context_version":"not_computed_primary_gpu_v1",
            "ground_boundary_version":volley_core::motion::GROUND_DETECTOR_VERSION,
            "materialization_version":"primary_detector_contacts_v6",
            "rally_score_version":volley_core::rally_score::RALLY_SCORE_VERSION,
            "settings":request.post.rallies,
            "team_side_version":volley_core::court_geometry::TEAM_SIDE_VERSION,
            "preliminary_rally_scope_version":"primary_gpu_rally_mask_v1",
            "preliminary_rally_scope_applied":false,
            "primary_ball_job_id":gpu_ball,"primary_rally_mask_sha256":sha,
            "ball_tracking_policy":crate::cpu_retrack::ball_track::LOCAL_POLICY,
            "project_id":request.project_id,"video":request.video,
            "source_replay_id":replay,"source_replay_sha256":sha,
            "source_touch_id":touch,"source_touch_sha256":sha,"sha256":sha,
            "leading_ball_rally_starts":[],"leading_ball_min_score":0.28
        }),
    );
    let saved = json!({
        "schema":SCHEMA,"project_id":request.project_id,"video":request.video,
        "status":"complete","pipeline_complete":true,"source_identity":identity,
        "gpu_model_stack":requested_gpu_model_stack(request.gpu.person_detector),
        "profile":{"gpu":request.gpu,"post":request.post},
        "gpu_jobs":{"ball":gpu_ball,"players":gpu_players},
        "gpu_rally_mask":{
            "schema":"volley-primary-rally-mask/1",
            "min_trajectory_seconds":request.gpu.primary_rallies.min_trajectory_seconds,
            "merge_gap_seconds":request.gpu.primary_rallies.merge_gap_seconds,
            "camera_return_seconds":request.gpu.primary_rallies.camera_return_seconds,
            "stationary_ball_ms":request.gpu.primary_rallies.stationary_ball_ms,
            "padding_before_ms":request.gpu.primary_rallies.padding_before_ms,
            "padding_after_ms":request.gpu.primary_rallies.padding_after_ms,
            "rally_intervals":[],
            "movement_filter_version":crate::cpu_retrack::ball_track::MOVEMENT_FILTER_VERSION,
            "min_rally_seconds":5.0,
            "serve_flight_version":volley_core::rally_reconstruction::serve_flight::SERVE_FLIGHT_VERSION,
            "ball_hold_version":volley_core::rally_reconstruction::ball_hold::BALL_HOLD_VERSION,
            "under_net_version":volley_core::rally_reconstruction::under_net::UNDER_NET_VERSION,
            "gameplay_contact_filter_version":crate::inference_full::GAMEPLAY_CONTACT_FILTER_VERSION,
            "ground_boundary_version":"ground_ends_rally_v10",
            "minimum_gameplay_contacts":request.gpu.primary_rallies.min_touch_candidates,
            "max_without_touch_frames":request.gpu.primary_rallies.max_without_touch_frames,
            "ground_detector":{"version":volley_core::motion::GROUND_DETECTOR_VERSION,"sha256":sha},
            "trajectory_detector_version":volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION,
            "touch_detector_sha256":sha,
            "ball_stabilizer":{
                "algorithm":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
                "trajectory_sha256":sha,
                "settings":volley_core::ball_interpolation::BallStabilizerSettings::default()
            }
        },
        "gpu_rally_mask_sha256":sha,
        "ball_stabilizer":{
            "schema":"volley-ball-stabilizer/1",
            "version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "source_replay_sha256":sha,
            "source_replay_id":replay,
            "artifact_id":trajectory_id,
            "trajectory_file":"trajectory.jsonl",
            "trajectory_sha256":sha,
            "frames":100,
            "settings":request.post.ball_stabilizer
        },
        "analysis_id":analysis,"cpu_runs":{"tracking":replay,"touches":touch,"rallies":rally},
        "postprocessing_id":rally
    });
    let mut saved = saved;
    let run_id = "1".repeat(32);
    saved["id"] = json!(run_id);
    saved["stage_checksums"] = stage_files::test_keys();
    let current = saved.clone();
    let directory = project_dir.join("native_studio_pipelines").join(&run_id);
    fs::create_dir_all(&directory).unwrap();
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();
    let state = AppState {
        repository_root: base.clone(),
        data_root: base.clone(),
        writes_enabled: false,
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
    };
    let mut prepared = saved.clone();
    prepared["court_revision"] = json!("field-net");
    prepared["analysis_range"] = json!({"start_sec":2.0,"end_sec":20.0});
    prepared["original_source"] = json!({"sha256":"original"});
    storage::write_json_atomic(&directory.join("status.json"), &prepared).unwrap();
    let video_hit = |snapshot: &Value, baseline| {
        let mut selected = request.clone();
        selected.baseline = Some(baseline);
        find_reusable(&state, &selected, &identity, "", false, snapshot).video
    };
    assert!(video_hit(&prepared, AnalysisBaseline::Fresh));
    let mut without_keys = prepared.clone();
    without_keys
        .as_object_mut()
        .unwrap()
        .remove("stage_checksums");
    without_keys
        .as_object_mut()
        .unwrap()
        .remove("stage_cache_keys");
    assert!(video_hit(&without_keys, AnalysisBaseline::Fresh));
    assert!(video_hit(&prepared, AnalysisBaseline::Run(rally.clone())));
    for boundary in ["start_sec", "end_sec"] {
        let mut trimmed = prepared.clone();
        trimmed["analysis_range"][boundary] = json!(10.0);
        assert!(!video_hit(&trimmed, AnalysisBaseline::Run(rally.clone())));
    }
    let mut edited = prepared.clone();
    edited["court_revision"] = json!("changed");
    assert!(!video_hit(&edited, AnalysisBaseline::Fresh));
    edited = prepared.clone();
    edited["original_source"]["sha256"] = json!("replacement");
    assert!(!video_hit(&edited, AnalysisBaseline::Fresh));
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();
    let with_baseline = |baseline| {
        let mut selected = request.clone();
        selected.baseline = Some(baseline);
        find_reusable(
            &state,
            &selected,
            &identity,
            &"2".repeat(32),
            false,
            &current,
        )
    };
    assert!(with_baseline(AnalysisBaseline::Fresh).ball.is_none());
    assert!(with_baseline(AnalysisBaseline::Launch("3".repeat(32)))
        .ball
        .is_none());
    assert!(with_baseline(AnalysisBaseline::Run(rally.clone()))
        .full
        .is_some());
    let mut changed = current.clone();
    changed["stage_checksums"]["fusion"] = json!("new");
    let partial = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &changed,
    );
    assert!(partial.ball.is_some() && partial.gpu.is_some() && partial.full.is_none());
    changed["stage_checksums"]["rallies"] = json!("new");
    let partial = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &changed,
    );
    assert!(partial.ball.is_some() && partial.gpu.is_none() && partial.full.is_none());
    changed["stage_checksums"]["ball"] = json!("new");
    assert!(find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &changed
    )
    .ball
    .is_none());
    let matching = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(
        matching.full.is_some(),
        "unchanged settings must reuse both versions"
    );
    assert!(matching.gpu.is_some());
    let replay_manifest = project_dir
        .join("native_cpu_replays")
        .join(&replay)
        .join("manifest.json");
    let current_track = storage::read_json(&replay_manifest).unwrap().unwrap();
    let mut with_plan = current_track.clone();
    with_plan["stable_plan_file"] = json!("stable_frames.jsonl");
    with_plan["stable_plan_totals"] = json!({"frames":100});
    with_plan["pose_refinement_input_sha256"] = json!(sha);
    storage::write_json_atomic(&replay_manifest, &with_plan).unwrap();
    let mut pose_request = request.clone();
    pose_request.gpu.pose_enabled = true;
    let mut pose_change = current.clone();
    pose_change["stage_checksums"]["pose"] = json!("old");
    assert!(!cached_crops(&state, &pose_request, &pose_change, &saved).has_plan());
    fs::write(
        replay_manifest.with_file_name("stable_frames.jsonl"),
        b"stable",
    )
    .unwrap();
    let crops = cached_crops(&state, &pose_request, &pose_change, &saved);
    assert!(crops.has_plan() && !crops.has_pose());
    pose_change["stage_checksums"]["boxes"] = json!("old");
    assert!(!cached_crops(&state, &pose_request, &pose_change, &saved).has_plan());
    let mut previous_track = current_track.clone();
    previous_track["track_association_version"] = json!("direct_rally_roster_v40");
    storage::write_json_atomic(&replay_manifest, &previous_track).unwrap();
    let old_roster = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(old_roster.gpu.is_some());
    assert!(old_roster.full.is_none());
    assert!(reusable_tracking(&project_dir, &request, &saved).is_none());
    storage::write_json_atomic(&replay_manifest, &current_track).unwrap();

    let rally_manifest = project_dir
        .join("native_cpu_rallies")
        .join(&rally)
        .join("manifest.json");
    let current_rallies = storage::read_json(&rally_manifest).unwrap().unwrap();
    let mut previous_rallies = current_rallies.clone();
    previous_rallies["rally_score_version"] = json!("old_rally_score");
    storage::write_json_atomic(&rally_manifest, &previous_rallies).unwrap();
    let track = reusable_tracking(&project_dir, &request, &saved).unwrap();
    let touches = reusable_touches(&project_dir, &request, &saved, &track).unwrap();
    assert!(reusable_rallies(&project_dir, &request, &saved, &track, &touches).is_none());
    assert!(!cpu_lineage_valid(&project_dir, &request, &saved));
    storage::write_json_atomic(&rally_manifest, &current_rallies).unwrap();

    let names = project_dir.join("native_analysis_names.json");
    let queue = "a".repeat(32);
    let older_id = "b".repeat(32);
    let head_dir = project_dir.join("native_studio_pipelines").join(&queue);
    let older_dir = project_dir.join("native_studio_pipelines").join(&older_id);
    fs::create_dir(&head_dir).unwrap();
    fs::create_dir(&older_dir).unwrap();
    let mut older = saved.clone();
    older["id"] = json!(older_id);
    older["started_ms"] = json!(1);
    storage::write_json_atomic(&older_dir.join("status.json"), &older).unwrap();
    saved["queue_id"] = json!(queue);
    saved["queue_runs"] = json!([queue, run_id]);
    saved["started_ms"] = json!(2);
    let mut head = saved.clone();
    head["id"] = json!(queue);
    head["video"] = json!("other.mp4");
    storage::write_json_atomic(&head_dir.join("status.json"), &head).unwrap();
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();
    let selected = with_baseline(AnalysisBaseline::Launch(queue.clone()));
    assert_eq!(selected.full.unwrap()["id"], run_id);
    let mut shared = request.clone();
    shared.baseline = Some(AnalysisBaseline::Launch(queue.clone()));
    let root = project_dir.join("native_studio_pipelines");
    head["court_revision"] = json!("other court");
    head["analysis_range"] = json!({"start_sec":5,"end_sec":7});
    storage::write_json_atomic(&head_dir.join("status.json"), &head).unwrap();
    assert_eq!(
        stage_files::project_changes(&root, &shared).unwrap(),
        json!([])
    );
    head["profile"]["post"]["interpolate_players"] = json!(!request.post.interpolate_players);
    storage::write_json_atomic(&head_dir.join("status.json"), &head).unwrap();
    let mut plan = current.clone();
    plan["project_changed_stages"] = stage_files::project_changes(&root, &shared).unwrap();
    assert_eq!(plan["project_changed_stages"], json!(["boxes", "tracking"]));
    assert!(stage_files::matches_stage(&saved, &plan, "ball"));
    assert!(!stage_files::matches_stage(&saved, &plan, "tracking"));
    assert!(!stage_files::matches_stage(&saved, &plan, "publish"));
    head["profile"] = saved["profile"].clone();
    storage::write_json_atomic(&head_dir.join("status.json"), &head).unwrap();
    storage::write_json_atomic(&names, &json!({format!("hidden_post:{queue}"):true})).unwrap();
    assert!(with_baseline(AnalysisBaseline::Launch(queue.clone()))
        .ball
        .is_none());
    assert!(stage_files::project_changes(&root, &shared).is_err());
    shared.baseline = Some(AnalysisBaseline::Fresh);
    assert_eq!(
        stage_files::project_changes(&root, &shared).unwrap(),
        json!([])
    );
    storage::write_json_atomic(&names, &json!({format!("hidden_launch:{queue}"):true})).unwrap();
    let deleted = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(
        deleted.gpu.is_none() && deleted.full.is_none(),
        "deleted launch and older results must not supply cache"
    );
    older["started_ms"] = json!(3);
    storage::write_json_atomic(&older_dir.join("status.json"), &older).unwrap();
    let newer = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(
        newer.gpu.is_some() && newer.full.is_some(),
        "a newer visible analysis remains reusable"
    );
    fs::remove_dir_all(head_dir).unwrap();
    fs::remove_dir_all(older_dir).unwrap();
    fs::remove_file(names).unwrap();
    for field in ["queue_id", "queue_runs", "started_ms"] {
        saved.as_object_mut().unwrap().remove(field);
    }
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();

    let new_pipeline = find_reusable(&state, &request, &identity, &"2".repeat(32), true, &current);
    assert!(new_pipeline.gpu.is_none() && new_pipeline.full.is_none());
    assert!(compatible_version(&saved, &request, &identity));

    let mut rally_blocks = saved.clone();
    rally_blocks["rally_block_pipeline"] = json!(true);
    rally_blocks["profile"]["gpu"]["pose_enabled"] = json!(true);
    rally_blocks["pose_pipeline_policy"] = json!(cpu_retrack::POSE_REFINEMENT_POLICY);
    request.gpu.pose_enabled = true;
    storage::write_json_atomic(&directory.join("status.json"), &rally_blocks).unwrap();
    request.post.tracking.min_track_observations += 1;
    let changed_roster =
        find_reusable(&state, &request, &identity, &"2".repeat(32), true, &current);
    assert!(
        changed_roster.gpu.is_some(),
        "Rally Roster settings do not affect raw detections"
    );
    assert!(
        changed_roster.full.is_none(),
        "Tracking and its consumers must rerun"
    );
    assert!(reusable_tracking(&project_dir, &request, &rally_blocks).is_none());
    rally_blocks["pose_pipeline_policy"] = json!("old_rtmpose_crop_policy");
    assert!(gpu_lineage_valid(
        &project_dir,
        &request,
        &identity,
        &rally_blocks
    ));
    request.post.tracking.min_track_observations -= 1;
    request.gpu.pose_enabled = false;

    let mut failed_pose = saved.clone();
    failed_pose["status"] = json!("failed");
    failed_pose["pipeline_complete"] = json!(false);
    failed_pose["profile"]["gpu"]["pose_enabled"] = json!(true);
    storage::write_json_atomic(&directory.join("status.json"), &failed_pose).unwrap();
    request.gpu.pose_enabled = true;
    request.mode = PipelineMode::Gpu;
    let recovered = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(recovered.full.is_none());
    assert!(
        recovered.gpu.is_some(),
        "failed RTMPose must reuse valid raw GPU evidence"
    );
    failed_pose["gpu_jobs"]["pose"] = json!("9".repeat(32));
    storage::write_json_atomic(&directory.join("status.json"), &failed_pose).unwrap();
    assert!(find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current
    )
    .gpu
    .is_none());
    request.gpu.pose_enabled = false;
    request.mode = PipelineMode::Full;
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();
    let mut old_profile = saved.clone();
    for key in ["interpolate_players", "interpolate_pose"] {
        old_profile["profile"]["post"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        old_profile["profile"]["gpu"][key] = json!(true);
    }
    storage::write_json_atomic(&directory.join("status.json"), &old_profile).unwrap();
    assert!(find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current
    )
    .full
    .is_some());
    assert!(selected_gpu(&state, &request, &identity, &analysis).is_ok());
    let mut previous = saved.clone();
    previous["gpu_rally_mask"]["serve_flight_version"] =
        json!("calibrated_opening_serve_flight_v6");
    previous["gpu_rally_mask"]["ball_stabilizer"]["algorithm"] = json!("ball_stabilizer_v30");
    previous["gpu_rally_mask"]["trajectory_detector_version"] =
        json!("piecewise_ballistic_motion_v25");
    previous["gpu_rally_mask"]["ground_detector"]["version"] = json!("court_ball_roll_v21");
    previous["gpu_rally_mask"]["source_frame_count"] = json!(600);
    previous["gpu_rally_mask"]["selected_frames"] = json!(300);
    previous["gpu_rally_mask"]["rally_intervals"] = json!([[12, 161], [320, 469]]);
    let mask_path = project_dir
        .join("native_gpu_runs")
        .join(&gpu_ball)
        .join("rally_mask.json");
    let bytes = serde_json::to_vec(&json!({
        "schema":"volley-primary-rally-mask-evidence/1",
        "ball_job_id":gpu_ball, "original_source":null,"analysis_range":null,
        "selected_frames":300,"mask":previous["gpu_rally_mask"]
    }))
    .unwrap();
    fs::write(&mask_path, &bytes).unwrap();
    previous["gpu_rally_mask_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    storage::write_json_atomic(&directory.join("status.json"), &previous).unwrap();
    assert!(!gpu_lineage_valid(
        &project_dir,
        &request,
        &identity,
        &previous
    ));
    assert!(find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current
    )
    .gpu
    .is_none());
    let mut post = request.clone();
    post.mode = PipelineMode::Post;
    post.source_analysis_id = Some(analysis.clone());
    let selected = selected_gpu(&state, &post, &identity, &analysis).unwrap();
    assert_eq!(
        selected["id"], run_id,
        "post-only must resolve the actual saved phase, not the standalone fallback"
    );
    let (scope, mask) = load_primary_rally_scope(&state, &request.project_id, &selected).unwrap();
    assert_eq!(scope.intervals, vec![(12, 161), (320, 469)]);
    assert_eq!(mask, previous["gpu_rally_mask"]);
    assert_eq!(
        scope.sha256,
        previous["gpu_rally_mask_sha256"].as_str().unwrap()
    );
    assert_eq!(fs::read(&mask_path).unwrap(), bytes);
    let mut corrupted = selected.clone();
    corrupted["gpu_rally_mask_sha256"] = json!("b".repeat(64));
    assert!(load_primary_rally_scope(&state, &request.project_id, &corrupted).is_err());
    fs::remove_file(mask_path).unwrap();
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();
    for (players, pose) in [(false, true), (true, false), (false, false)] {
        request.post.interpolate_players = players;
        request.post.interpolate_pose = pose;
        let changed = find_reusable(
            &state,
            &request,
            &identity,
            &"2".repeat(32),
            false,
            &current,
        );
        assert!(changed.full.is_none());
        assert!(changed.gpu.is_some());
        assert!(!cpu_lineage_valid(&project_dir, &request, &saved));
    }
    request.post.interpolate_players = true;
    request.post.interpolate_pose = true;
    request.post.ball_stabilizer.max_gap_frames = 8;
    let changed = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(
        changed.full.is_none(),
        "changed Ball Stabilizer must invalidate CPU results"
    );
    assert!(
        changed.gpu.is_none(),
        "changing the primary trajectory invalidates dependent player detections"
    );
    assert!(cpu_lineage_valid(&project_dir, &request, &saved));
    request.post.ball_stabilizer = Default::default();
    storage::write_json_atomic(&directory.join("status.json"), &saved).unwrap();
    let mut legacy = saved.clone();
    legacy["gpu_model_stack"] = json!("vballnet_rtmdet_rtmpose_tiled_coco17_v3");
    assert!(!compatible_version(&legacy, &request, &identity));
    assert!(gpu_lineage_valid(&project_dir, &request, &identity, &saved));
    assert!(cpu_lineage_valid(&project_dir, &request, &saved));
    for version in [
        "ball_stabilizer_v1",
        "ball_stabilizer_v2",
        "ball_stabilizer_v3",
        "ball_stabilizer_v4",
        "ball_stabilizer_v5",
    ] {
        let mut old_version = saved.clone();
        old_version["ball_stabilizer"]["version"] = json!(version);
        assert!(
            !cpu_lineage_valid(&project_dir, &request, &old_version),
            "Previous Ball Stabilizer algorithm must invalidate CPU reuse"
        );
    }
    let trajectory_manifest = project_dir
        .join("native_cpu_ball_stabilizer")
        .join(&trajectory_id)
        .join("manifest.json");
    let current_trajectory: Value =
        serde_json::from_slice(&fs::read(&trajectory_manifest).unwrap()).unwrap();
    let mut previous_trajectory = current_trajectory.clone();
    previous_trajectory["algorithm_version"] = json!("ball_stabilizer_v1");
    storage::write_json_atomic(&trajectory_manifest, &previous_trajectory).unwrap();
    assert!(
        !cpu_lineage_valid(&project_dir, &request, &saved),
        "An old saved trajectory must invalidate CPU reuse"
    );
    storage::write_json_atomic(&trajectory_manifest, &current_trajectory).unwrap();
    assert!(cpu_lineage_valid(&project_dir, &request, &saved));
    let touch_manifest = project_dir
        .join("native_cpu_touch_runs")
        .join(&touch)
        .join("manifest.json");
    let original_touch: Value =
        serde_json::from_slice(&fs::read(&touch_manifest).unwrap()).unwrap();
    for (field, old_value) in [
        (
            "trajectory_detector_version",
            json!("piecewise_ballistic_motion_v8"),
        ),
        ("initial_serve_attribution_version", Value::Null),
        ("body_trajectory_intersection_required", json!(true)),
        (
            "automatic_action_prediction_method",
            json!("pose_keypoints_motion_v1_or_unknown_touch"),
        ),
        (
            "automatic_action_prediction_method",
            json!("pose_keypoints_v1_with_geometry_fallback"),
        ),
    ] {
        let mut incompatible = original_touch.clone();
        incompatible[field] = old_value;
        storage::write_json_atomic(&touch_manifest, &incompatible).unwrap();
        assert!(
            !cpu_lineage_valid(&project_dir, &request, &saved),
            "Old CPU evidence must not be reused after pose policy changes: {field}"
        );
        let reusable = find_reusable(
            &state,
            &request,
            &identity,
            &"2".repeat(32),
            false,
            &current,
        );
        assert!(reusable.full.is_none());
        assert!(reusable.gpu.is_some());
    }
    storage::write_json_atomic(&touch_manifest, &original_touch).unwrap();
    assert!(cpu_lineage_valid(&project_dir, &request, &saved));
    assert!(touch_inputs_current(
        &state,
        &project_dir,
        &request,
        &analysis,
        &original_touch
    ));
    let mut stale_training = original_touch.clone();
    stale_training["human_training_touch_sha256"] = json!("c".repeat(64));
    assert!(!touch_inputs_current(
        &state,
        &project_dir,
        &request,
        &analysis,
        &stale_training
    ));

    // Reconstructing touches differently reuses the same GPU analysis.
    request.post.touches.threshold = 0.61;
    let changed_cpu = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(changed_cpu.full.is_none());
    assert!(
        changed_cpu.gpu.is_some(),
        "CPU change must reuse the GPU fusion"
    );
    assert!(compatible_version(&saved, &request, &identity));
    let track = reusable_tracking(&project_dir, &request, &saved).unwrap();
    assert_eq!(track["replay_id"], replay);
    assert!(reusable_touches(&project_dir, &request, &saved, &track).is_none());

    let mut full_scan_fallback = saved.clone();
    full_scan_fallback["gpu_rally_mask"]["fallback_reason"] =
        json!("no_reliable_moving_ball_intervals");
    assert!(!gpu_lineage_valid(
        &project_dir,
        &request,
        &identity,
        &full_scan_fallback
    ));
    assert!(gpu_lineage_valid(&project_dir, &request, &identity, &saved));
    assert_ne!(
        saved["profile"]["post"],
        serde_json::to_value(&request.post).unwrap()
    );

    // Changing inference parameters or video identity cannot reuse the GPU branch.
    request.gpu.stride = 8;
    let changed_gpu = find_reusable(
        &state,
        &request,
        &identity,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(changed_gpu.full.is_none() && changed_gpu.gpu.is_none());
    assert!(!compatible_version(&saved, &request, &identity));
    request.gpu.stride = 9;
    let other_source = json!({"bytes":2048,"mtime_ns":123456790u64});
    let replaced_source = find_reusable(
        &state,
        &request,
        &other_source,
        &"2".repeat(32),
        false,
        &current,
    );
    assert!(replaced_source.gpu.is_none() && replaced_source.full.is_none());
    assert!(!compatible_version(&saved, &request, &other_source));
    assert!(!gpu_lineage_valid(
        &project_dir,
        &request,
        &other_source,
        &saved
    ));

    // Forged lineage cannot be selected even when a profile matches.
    let mut tampered = saved.clone();
    tampered["gpu_jobs"]["ball"] = json!("7".repeat(32));
    assert!(!gpu_lineage_valid(
        &project_dir,
        &request,
        &identity,
        &tampered
    ));
    tampered = saved.clone();
    tampered["cpu_runs"]["tracking"] = json!("8".repeat(32));
    assert!(!cpu_lineage_valid(&project_dir, &request, &tampered));
    // Diagnostics persist the exact native arguments and process argv.
    let logfile = directory.join("status.json");
    log_native(
        &logfile,
        "GPU",
        "inference_full::start",
        json!({"model":"ball","stride":9,"cpu_threads":8}),
    )
    .unwrap();
    log_entry(
        &logfile,
        "info",
        "invocation",
        "Подготовка",
        "FFmpeg Command::spawn",
        Some(json!({"type":"process","name":"ffmpeg",
            "argv":["ffmpeg","-i","match.mp4","-y","output.mp4"]})),
    )
    .unwrap();
    let gpu_selected = selected_gpu(&state, &request, &identity, &analysis).unwrap();
    assert_eq!(gpu_selected["analysis_id"], analysis);
    assert_eq!(gpu_selected["gpu_jobs"]["ball"], gpu_ball);
    assert!(selected_gpu(&state, &request, &identity, &"7".repeat(32)).is_err());
    assert!(selected_gpu(
        &state,
        &request,
        &json!({"bytes":42,"mtime_ns":123456789u64}),
        &analysis
    )
    .is_err());
    let handler_state = Arc::new(state);
    let Json(first) = log(
        State(handler_state.clone()),
        Query(LogQuery {
            project_id: "abc123def456".into(),
            id: run_id.clone(),
            after: 0,
        }),
    )
    .await
    .unwrap();
    assert_eq!(first["schema"], "volley-studio-pipeline-log/1");
    assert_eq!(first["entries"].as_array().unwrap().len(), 2);
    assert_eq!(first["entries"][0]["call"]["name"], "inference_full::start");
    assert_eq!(first["entries"][0]["call"]["arguments"]["stride"], 9);
    assert_eq!(first["entries"][1]["call"]["argv"][1], "-i");
    assert_eq!(first["next_offset"], 2);
    let Json(second) = log(
        State(handler_state.clone()),
        Query(LogQuery {
            project_id: "abc123def456".into(),
            id: run_id.clone(),
            after: 1,
        }),
    )
    .await
    .unwrap();
    assert_eq!(second["entries"].as_array().unwrap().len(), 1);
    assert_eq!(second["entries"][0]["call"]["type"], "process");
    assert!(log(
        State(handler_state.clone()),
        Query(LogQuery {
            project_id: "abc123def456".into(),
            id: "7".repeat(32),
            after: 0
        })
    )
    .await
    .is_err());
    fs::write(
        directory.join("events.jsonl"),
        concat!(
            "{\"timestamp_ms\":1000,\"kind\":\"stage_start\",\"stage\":\"GPU\"}\n",
            "{\"timestamp_ms\":3000,\"kind\":\"stage_start\",\"stage\":\"CPU\"}\n",
            "{\"timestamp_ms\":4500,\"kind\":\"event\",\"stage\":\"Анализ\"}\n"
        ),
    )
    .unwrap();
    let history = history_rows(&handler_state, "abc123def456", 0).unwrap();
    assert_eq!(history["runs"][0]["id"], run_id);
    assert_eq!(history["runs"][0]["duration_ms"], 3500);
    assert_eq!(history["runs"][0]["analysis_id"], analysis);
    assert_eq!(history["runs"][0]["gpu_jobs"], saved["gpu_jobs"]);
    assert_eq!(history["runs"][0]["cpu_runs"], saved["cpu_runs"]);
    assert_eq!(
        history["runs"][0]["profile"]["gpu"]["pose_enabled"],
        saved["profile"]["gpu"]["pose_enabled"]
    );
    assert_eq!(history["runs"][0]["automatic_identity_available"], false);
    assert_eq!(history["runs"][0]["stages"][0]["duration_ms"], 2000);
    assert_eq!(history["runs"][0]["stages"][1]["duration_ms"], 1500);
    // CPU can use a standalone GPU fusion with no Studio pipeline record.
    fs::remove_file(directory.join("status.json")).unwrap();
    let player_manifest = project_dir
        .join("native_gpu_runs")
        .join(&gpu_players)
        .join("manifest.json");
    let mut raw: Value = serde_json::from_slice(&fs::read(&player_manifest).unwrap()).unwrap();
    raw["person_pipeline"] =
        json!("rfdetr_large_da7f1bc1_detector_boxes_pose_deferred_sampled_bytetrack_lowconf_v4");
    storage::write_json_atomic(&player_manifest, &raw).unwrap();
    let source = selected_gpu(&handler_state, &request, &identity, &analysis).unwrap();
    assert_eq!(source["gpu_jobs"]["ball"], gpu_ball);
    assert_eq!(source["gpu_jobs"]["players"], gpu_players);
    assert_eq!(source["profile"]["gpu"]["stride"], 9);
    assert_eq!(source["profile"]["gpu"]["person_detector"], "rfdetr-large");
    assert!(selected_gpu(
        &handler_state,
        &request,
        &json!({"bytes":42,"mtime_ns":123456789u64}),
        &analysis
    )
    .is_err());
    // Regression: the user-selected GPU source is valid even when the
    // browser sends a different/default GPU profile for CPU-only runs.
    // Such a run must never invoke a model or write a GPU stage status.
    let mut post = request.clone();
    post.mode = PipelineMode::Post;
    post.source_analysis_id = Some(analysis.clone());
    post.gpu.stride = 3;
    let selected = selected_gpu(&handler_state, &post, &identity, &analysis).unwrap();
    assert_eq!(selected["analysis_id"], analysis);
    assert_eq!(selected["gpu_jobs"]["ball"], gpu_ball);
    assert!(!post.mode.allows_gpu_execution());
    let untouched = directory.join("post-must-not-write-gpu.json");
    let mut post_status = json!({"stage":"CPU-only"});
    let refusal = gpu(
        &handler_state,
        &post,
        ModelKind::Ball,
        &AtomicBool::new(false),
        &untouched,
        &mut post_status,
        8.0,
        36.0,
    )
    .await
    .unwrap_err();
    assert!(refusal.contains("не имеет права запускать GPU"));
    assert!(!untouched.exists());
    assert_eq!(post_status["stage"], "CPU-only");
    for index in 0..26 {
        let id = format!("{index:032x}");
        let run = project_dir.join("native_studio_pipelines").join(&id);
        fs::create_dir_all(&run).unwrap();
        fs::write(
            run.join("status.json"),
            serde_json::to_vec(&json!({
                "schema":SCHEMA,"id":id,"project_id":"abc123def456","status":"complete"
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let indexed_status = status_snapshot(
        &handler_state,
        &StatusQuery {
            project_id: "abc123def456".into(),
            id: Some(format!("{:032x}", 0)),
            queue_id: None,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(indexed_status.0, format!("{:032x}", 0));
    assert_eq!(indexed_status.1["status"], "complete");
    let page = history_rows(&handler_state, "abc123def456", 0).unwrap();
    assert_eq!(page["runs"].as_array().unwrap().len(), 25);
    assert_eq!(page["next_offset"], 25);
    assert_eq!(page["has_more"], true);
    let page2 = history_rows(&handler_state, "abc123def456", 25).unwrap();
    assert_eq!(page2["runs"].as_array().unwrap().len(), 1);
    assert_eq!(page2["has_more"], false);
    let ids = vec!["a".repeat(32), "b".repeat(32)];
    let queue_root = project_dir.join("native_studio_pipelines");
    for (index, id) in ids.iter().enumerate() {
        let dir = queue_root.join(id);
        fs::create_dir(&dir).unwrap();
        save(&dir.join("status.json"), &json!({
            "schema":SCHEMA,"id":id,"project_id":"abc123def456","queue_id":ids[0],
            "queue_runs":ids,"mode":"full","video":format!("{index}.mp4"),
            "status":if index == 0 {"complete"} else {"running"},
            "started_ms":1000 + index * 1000,"finished_ms":if index == 0 {Some(4000)} else {None}
        })).unwrap();
    }
    let active = ids.iter().cloned().collect();
    let page = archived_history_rows(&handler_state, "abc123def456", 0, &active).unwrap();
    assert_eq!(page["runs"].as_array().unwrap().len(), 25);
    assert!(page["runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["id"] != ids[0] && row["id"] != ids[1]));
    let path = queue_root.join(&ids[1]).join("status.json");
    let mut second = read(&path).unwrap();
    second["status"] = json!("failed");
    second["error"] = json!("test failure");
    second["finished_ms"] = json!(5000);
    save(&path, &second).unwrap();
    let page = archived_history_rows(&handler_state, "abc123def456", 0, &BTreeSet::new()).unwrap();
    let row = &page["runs"][0];
    assert_eq!(row["id"], ids[0]);
    assert_eq!(row["project_id"], "abc123def456");
    assert!(row["videos"]
        .as_array()
        .unwrap()
        .iter()
        .all(|video| video["project_id"] == "abc123def456"));
    assert_eq!(row["status"], "failed");
    assert_eq!(row["duration_ms"], 4000);
    assert_eq!(row["videos"].as_array().unwrap().len(), 2);
    second["status"] = json!("complete");
    second["error"] = Value::Null;
    save(&path, &second).unwrap();
    let page = archived_history_rows(&handler_state, "abc123def456", 0, &BTreeSet::new()).unwrap();
    assert_eq!(page["runs"][0]["status"], "complete");
    assert_eq!(
        archived_history_rows(&handler_state, "abc123def456", 25, &BTreeSet::new()).unwrap()
            ["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for id in ids {
        fs::remove_dir_all(queue_root.join(id)).unwrap();
    }
    clear_history_rows(&handler_state, "abc123def456", None).unwrap();
    assert!(
        history_rows(&handler_state, "abc123def456", 0).unwrap()["runs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(project_dir
        .join("native_studio_pipelines")
        .join(format!("{:032x}", 0))
        .join("status.json")
        .exists());
    let new_id = "f".repeat(32);
    let new_run = project_dir.join("native_studio_pipelines").join(&new_id);
    fs::create_dir_all(&new_run).unwrap();
    fs::write(
        new_run.join("status.json"),
        serde_json::to_vec(
            &json!({"schema":SCHEMA,"id":new_id,"project_id":"abc123def456","status":"complete"}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        history_rows(&handler_state, "abc123def456", 0).unwrap()["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    clear_history_rows(&handler_state, "abc123def456", Some(&new_id)).unwrap();
    assert_eq!(
        history_rows(&handler_state, "abc123def456", 0).unwrap()["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    clear_history_rows(&handler_state, "abc123def456", None).unwrap();
    assert!(
        history_rows(&handler_state, "abc123def456", 0).unwrap()["runs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    fs::remove_dir_all(base).unwrap();
}
