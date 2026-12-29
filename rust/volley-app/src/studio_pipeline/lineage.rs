use super::*;

const MAX_SOURCE_MANIFEST: u64 = 32 * 1024;
const MAX_SOURCE_EVIDENCE: u64 = 64 * 1024 * 1024 * 1024;
const MAX_PIPELINES: usize = 1000;

/// Version branching is based on the entire GPU profile AND the immutable
/// prepared-media identity. A change confined to CPU settings only branches
/// under the existing fused GPU source. Metadata is never sufficient for
/// claims of valid raw evidence: CPU processors verify SHA-256 when reading.
#[derive(Default)]
pub(super) struct ExistingVersions {
    pub(super) video: bool,
    pub(super) ball: Option<Value>,
    pub(super) gpu: Option<Value>,
    pub(super) full: Option<Value>,
}
pub(super) fn saved_stage(project: &Path, directory: &str, id: &str, file: &str) -> Option<Value> {
    if !valid_id(id) {
        return None;
    }
    let parent = project.join(directory);
    storage::safe_folder(&parent).ok()?;
    let dir = parent.join(id);
    storage::safe_folder(&dir).ok()?;
    let manifest_file = storage::safe_file(&dir, "manifest.json", MAX_SOURCE_MANIFEST).ok()?;
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_file).ok()?).ok()?;
    let evidence = storage::safe_file(&dir, file, MAX_SOURCE_EVIDENCE).ok()?;
    if fs::metadata(evidence).ok()?.len() == 0 || !valid_sha(&manifest["sha256"]) {
        return None;
    }
    Some(manifest)
}
fn valid_sha(value: &Value) -> bool {
    value.as_str().is_some_and(volley_core::contracts::sha256)
}

pub(super) fn shared_pose_source(pose: &Value) -> bool {
    matches!(
        pose["decode_pipeline"].as_str(),
        Some("gpu_resident_nvdec_primary_v1" | "shared_primary_native_rgb_v2")
    )
}
pub(super) fn primary_mask_readable(mask: &Value) -> bool {
    mask["schema"] == "volley-primary-rally-mask/1"
        && mask["fallback_reason"].is_null()
        && mask["rally_intervals"].is_array()
        && crate::cpu_retrack::ball_track::movement_filter_supported(
            mask["movement_filter_version"].as_str(),
        )
        && mask["min_rally_seconds"] == 5.0
        && mask["ball_stabilizer"]["algorithm"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
        && valid_sha(&mask["ball_stabilizer"]["trajectory_sha256"])
        && mask["ground_detector"]["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
        && valid_sha(&mask["ground_detector"]["sha256"])
        && mask["trajectory_detector_version"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
        && valid_sha(&mask["touch_detector_sha256"])
}

pub(super) fn primary_mask_current(mask: &Value) -> bool {
    primary_mask_readable(mask)
        && mask["movement_filter_version"]
            == crate::cpu_retrack::ball_track::MOVEMENT_FILTER_VERSION
        && mask["ball_stabilizer"]["algorithm"]
            == volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
        && mask["serve_flight_version"]
            == volley_core::rally_reconstruction::serve_flight::SERVE_FLIGHT_VERSION
        && mask["ball_hold_version"]
            == volley_core::rally_reconstruction::ball_hold::BALL_HOLD_VERSION
        && mask["under_net_version"]
            == volley_core::rally_reconstruction::under_net::UNDER_NET_VERSION
        && mask["gameplay_contact_filter_version"]
            == crate::inference_full::GAMEPLAY_CONTACT_FILTER_VERSION
        && mask["ground_boundary_version"] == "ground_ends_rally_v10"
        && mask["ground_detector"]["version"] == volley_core::motion::GROUND_DETECTOR_VERSION
        && mask["trajectory_detector_version"]
            == volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION
}

pub(super) fn gpu_lineage_valid(
    project: &Path,
    request: &StartRequest,
    identity: &Value,
    saved: &Value,
) -> bool {
    let Some(fusion_id) = saved["analysis_id"].as_str().filter(|id| valid_id(id)) else {
        return false;
    };
    let Some(ball_id) = saved["gpu_jobs"]["ball"].as_str().filter(|id| valid_id(id)) else {
        return false;
    };
    let mask = &saved["gpu_rally_mask"];
    if !(if request.mode == PipelineMode::Post {
        primary_mask_readable(mask)
    } else {
        primary_mask_current(mask)
    }) {
        return false;
    }
    if request.mode.allows_gpu_execution()
        && (mask["min_trajectory_seconds"]
            != json!(request.gpu.primary_rallies.min_trajectory_seconds)
            || mask["merge_gap_seconds"] != json!(request.gpu.primary_rallies.merge_gap_seconds)
            || mask["camera_return_seconds"]
                != json!(request.gpu.primary_rallies.camera_return_seconds)
            || mask["stationary_ball_ms"] != json!(request.gpu.primary_rallies.stationary_ball_ms)
            || mask["padding_before_ms"] != json!(request.gpu.primary_rallies.padding_before_ms)
            || mask["padding_after_ms"] != json!(request.gpu.primary_rallies.padding_after_ms)
            || mask["minimum_gameplay_contacts"]
                != json!(request.gpu.primary_rallies.min_touch_candidates)
            || mask["max_without_touch_frames"]
                != json!(request.gpu.primary_rallies.max_without_touch_frames)
            || mask["ball_stabilizer"]["settings"] != json!(request.post.ball_stabilizer))
    {
        return false;
    }
    let Some(players_id) = saved["gpu_jobs"]["players"]
        .as_str()
        .filter(|id| valid_id(id))
    else {
        return false;
    };
    let Some(fusion) = saved_stage(project, "native_gpu_fusions", fusion_id, "frames.jsonl") else {
        return false;
    };
    if fusion["schema"] != "volley-native-gpu-fusion/1"
        || fusion["state"] != "raw_candidates_fused"
        || fusion["fusion_id"] != fusion_id
        || fusion["project_id"] != request.project_id
        || fusion["video"] != request.video
        || fusion["source_identity"] != *identity
        || fusion["analysis_range"] != json!(request.analysis_range)
        || fusion["sources"]["vballnet"]["job_id"] != ball_id
        || fusion["sources"]["person_pose"]["job_id"] != players_id
        || fusion["player_sampling_period_frames"] != request.gpu.pose_stride
    {
        return false;
    }
    for (id, model, source) in [
        (ball_id, "ball", "vballnet"),
        (players_id, "players", "person_pose"),
    ] {
        let Some(raw) = saved_stage(project, "native_gpu_runs", id, "detections.jsonl") else {
            return false;
        };
        if !volley_core::contracts::gpu_manifest(
            &raw,
            &request.project_id,
            &request.video,
            id,
            model,
        ) || raw["source_identity"] != *identity
            || raw["analysis_range"] != json!(request.analysis_range)
            || raw["stride"] != request.gpu.stride
            || (model == "players"
                && raw["person_sampling_period_frames"] != request.gpu.pose_stride)
            || raw["sha256"] != fusion["sources"][source]["sha256"]
        {
            return false;
        }
    }
    if request.mode.allows_gpu_execution()
        && request.gpu.pose_enabled
        && saved["rally_block_pipeline"] != true
        && saved["pose_pipeline_policy"] != cpu_retrack::POSE_REFINEMENT_POLICY
    {
        let Some(pose_id) = saved["gpu_jobs"]["pose"].as_str().filter(|id| valid_id(id)) else {
            return false;
        };
        let Some(pose) = saved_stage(project, "native_gpu_pose_runs", pose_id, "poses.jsonl")
        else {
            return false;
        };
        if pose["schema"] != "volley-native-gpu-pose/1"
            || pose["state"] != "pose_evidence_complete"
            || pose["pose_run_id"] != pose_id
            || pose["fusion_id"] != fusion_id
            || pose["model_sha256"] != volley_inference::pose::MODEL_SHA256
            || pose["stride"]
                != request
                    .gpu
                    .pose_mode
                    .effective_stride(request.gpu.pose_stride)
            || pose["pose_mode"].as_str().unwrap_or("photo") != request.gpu.pose_mode.name()
            || pose["project_id"] != request.project_id
            || pose["video"] != request.video
            || pose["source_identity"] != *identity
            || pose["source_fusion_sha256"] != fusion["sha256"]
            || !shared_pose_source(&pose)
        {
            return false;
        }
        if saved["gpu_model_stack"] == requested_gpu_model_stack(request.gpu.person_detector)
            && saved["zero_copy_request"].as_bool().unwrap_or(false) == zero_copy_requested()
            && (!matches!(
                pose["box_source_version"].as_str(),
                Some(
                    "detector_observed_sampling_v1"
                        | "detector_observed_and_bounded_interpolated_v1"
                )
            ) || pose["source_person_sampling_period_frames"] != request.gpu.pose_stride
                || pose["interpolate_players"] != false
                || pose["stride"] != request.gpu.pose_stride
                || !pose["crop_plan_file"].is_null()
                || pose["pixel_source_version"]
                    != if saved["zero_copy_active"] == true {
                        "original_nv12_cuda_v1"
                    } else {
                        "original_full_resolution_rgb24_v1"
                    }
                || pose["coordinate_system"] != "normalized_original_display_v1")
        {
            return false;
        }
    }
    true
}
fn reusable_boxes(project: &Path, request: &StartRequest, saved: &Value) -> Option<Value> {
    let fusion = saved["analysis_id"].as_str()?;
    let replay = saved["primary_tracking"]["replay_id"]
        .as_str()
        .or_else(|| saved["cpu_runs"]["tracking"].as_str())?;
    let fusion_manifest = saved_stage(project, "native_gpu_fusions", fusion, "frames.jsonl")?;
    let track = saved_stage(
        project,
        "native_cpu_replays",
        replay,
        "tracked_frames.jsonl",
    )?;
    let mut settings = request.post.tracking;
    settings.min_track_observations = cpu_retrack::confirmation_threshold(
        settings.min_track_observations,
        fusion_manifest["player_sampling_period_frames"].as_u64(),
    );
    (track["schema"] == "volley-native-cpu-tracking/1"
        && track["state"] == "provisional_tracklets_rebuilt"
        && track["replay_id"] == replay
        && track["project_id"] == request.project_id
        && track["video"] == request.video
        && track["original_source"] == saved["original_source"]
        && track["analysis_range"] == json!(request.analysis_range)
        && track["source_fusion_id"] == fusion
        && track["source_fusion_sha256"] == fusion_manifest["sha256"]
        && track["court_revision"] == saved["court_revision"]
        && track["player_frame_scope_version"] == "primary_gpu_selected_intervals_v1"
        && track["player_frame_scope_ball_job_id"] == saved["gpu_jobs"]["ball"]
        && valid_sha(&saved["gpu_rally_mask_sha256"])
        && track["player_frame_scope_sha256"] == saved["gpu_rally_mask_sha256"]
        && track["ball_selection_policy"] == "vballnet_only_v1"
        && track["track_association_version"] == cpu_retrack::TRACK_ASSOCIATION_VERSION
        && track["settings"] == json!(settings)
        && track["interpolate_players"] == request.post.interpolate_players
        && track["interpolated_positions_version"]
            == if request.post.interpolate_players {
                cpu_retrack::PLAYER_INTERPOLATION_VERSION
            } else {
                "disabled_v1"
            })
    .then_some(track)
}

fn poses_match(track: &Value, request: &StartRequest) -> bool {
    let pose_ready = track["pose_refinement_policy"] == cpu_retrack::POSE_REFINEMENT_POLICY;
    track["interpolate_pose"] == request.post.interpolate_pose
        && pose_ready == request.gpu.pose_enabled
        && (!pose_ready
            || (track["refined_pose_model_sha256"] == volley_inference::pose::MODEL_SHA256
                && track["pose_sampling"]
                    == cpu_retrack::pose_sampling_contract(
                        request.post.ball_stabilizer,
                        request.gpu.pose_sampling(),
                    )))
}

pub(super) fn reusable_tracking(
    project: &Path,
    request: &StartRequest,
    saved: &Value,
) -> Option<Value> {
    reusable_boxes(project, request, saved).filter(|track| poses_match(track, request))
}

pub(super) fn cached_crops(
    app: &AppState,
    request: &StartRequest,
    current: &Value,
    saved: &Value,
) -> cpu_retrack::CachedCrops {
    if !request.gpu.pose_enabled
        || !stage_files::matches_stage(saved, current, "boxes")
        || !stage_files::matches_stage(saved, current, "fusion")
    {
        return Default::default();
    }
    let project = projects::project_root(app).join(&request.project_id);
    let Some(track) = reusable_boxes(&project, request, saved) else {
        return Default::default();
    };
    let pose = stage_files::matches_stage(saved, current, "pose") && poses_match(&track, request);
    cpu_retrack::cached_crops(&project, track, pose)
}

pub(super) fn reusable_touches(
    project: &Path,
    request: &StartRequest,
    saved: &Value,
    track: &Value,
) -> Option<Value> {
    let replay = track["replay_id"].as_str()?;
    let touch = saved["cpu_runs"]["touches"].as_str()?;
    let touches = saved_stage(
        project,
        "native_cpu_touch_runs",
        touch,
        "touch_candidates.jsonl",
    )?;
    let settings = cpu_touches::published_touch_settings(Some(request.post.touches)).ok()?;
    let artifact_id = touches["ball_stabilizer"]["artifact_id"].as_str()?;
    let trajectory = saved_stage(
        project,
        "native_cpu_ball_stabilizer",
        artifact_id,
        "trajectory.jsonl",
    )?;
    if trajectory["schema"] != "volley-native-stabilized-ball-trajectory/1"
        || trajectory["algorithm_version"]
            != volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
        || trajectory["state"] != "complete"
        || trajectory["artifact_id"] != artifact_id
        || trajectory["file"] != "trajectory.jsonl"
        || trajectory["sha256"] != touches["ball_stabilizer"]["trajectory_sha256"]
        || trajectory["source_replay_id"] != replay
        || trajectory["source_replay_sha256"] != touches["source_replay_sha256"]
        || trajectory["settings"] != touches["ball_stabilizer"]["settings"]
        || trajectory["frames"] != touches["ball_stabilizer"]["frames"]
        || touches["ball_stabilizer"]["trajectory_file"] != "trajectory.jsonl"
    {
        return None;
    }

    (touches["source_replay_sha256"] == track["sha256"]
        && touches["schema"] == "volley-native-cpu-touch-proposals/1"
        && touches["state"] == "motion_gated_touch_proposals"
        && touches["settings"] == json!(settings)
        && touches["body_trajectory_intersection_required"] == settings.require_pose
        && touches["method"] == "vballnet_touch_detector_v10"
        && touches["automatic_action_prediction_method"]
            == if touches["pose_classification_requested"] == true {
                volley_core::pose_classification::ACTION_PREDICTION_POLICY_VERSION
            } else {
                "unknown_touch_no_pose"
            }
        && touches["preliminary_rally_scope_version"] == "primary_gpu_rally_mask_v1"
        && touches["primary_ball_job_id"] == saved["gpu_jobs"]["ball"]
        && touches["primary_rally_mask_sha256"] == saved["gpu_rally_mask_sha256"]
        && touches["preliminary_rally_settings"] == json!(request.post.rallies)
        && touches["preliminary_rally_scope_applied"]
            .as_bool()
            .is_some()
        && touches["touch_id"] == touch
        && touches["source_replay_id"] == replay
        && touches["ball_stabilizer"]["schema"] == "volley-ball-stabilizer/1"
        && touches["ball_stabilizer"]["version"]
            == volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
        && touches["ball_stabilizer"]["settings"]
            == if saved["gpu_rally_mask"]["ball_stabilizer"]["trajectory_sha256"].is_string() {
                saved["gpu_rally_mask"]["ball_stabilizer"]["settings"].clone()
            } else {
                json!(request.post.ball_stabilizer)
            }
        && touches["ball_stabilizer"]["source_replay_sha256"] == touches["source_replay_sha256"]
        && saved["ball_stabilizer"] == touches["ball_stabilizer"]
        && touches["project_id"] == request.project_id
        && touches["video"] == request.video
        && touches["court_revision"] == saved["court_revision"]
        && touches["initial_serve_attribution_version"]
            == crate::cpu_touches::INITIAL_SERVE_ATTRIBUTION_VERSION
        && touches["touch_side_attribution_version"]
            == crate::court_touch::TOUCH_SIDE_ATTRIBUTION_VERSION
        && touches["trajectory_detector_version"]
            == volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION
        && touches["ground_detector_version"] == volley_core::motion::GROUND_DETECTOR_VERSION
        && touches["terminal_net_return_version"]
            == volley_core::motion::TERMINAL_NET_RETURN_VERSION
        && touches["ball_tracking_policy"] == crate::cpu_retrack::ball_track::LOCAL_POLICY
        && touches["leading_ball_rally_starts"] == json!([]))
    .then_some(touches)
}

pub(super) fn touch_inputs_current(
    app: &AppState,
    project: &Path,
    request: &StartRequest,
    fusion: &str,
    touches: &Value,
) -> bool {
    let Ok(examples) = crate::training_samples::touch_examples(app) else {
        return false;
    };
    let Ok(bytes) = serde_json::to_vec(&examples) else {
        return false;
    };
    let digest = format!("{:x}", Sha256::digest(bytes));
    if touches["human_training_touch_sha256"] != digest {
        return false;
    }
    let Ok(pose) = crate::native_preview_pose::source_info(project, fusion) else {
        return false;
    };
    let pose_requested = request.post.pose_classification || pose.is_some();
    touches["pose_classification_requested"] == pose_requested
        && touches["pose_source"]
            == json!(pose
                .map(|(id, sha, stride)| json!({"pose_run_id":id,"sha256":sha,"stride":stride})))
}

pub(super) fn reusable_rallies(
    project: &Path,
    request: &StartRequest,
    saved: &Value,
    track: &Value,
    touches: &Value,
) -> Option<Value> {
    let replay = track["replay_id"].as_str()?;
    let touch = touches["touch_id"].as_str()?;
    let rally = saved["postprocessing_id"].as_str()?;
    let rallies = saved_stage(
        project,
        "native_cpu_rallies",
        rally,
        "rally_candidates.jsonl",
    )?;
    (saved["cpu_runs"]["rallies"] == rally
        && rallies["preliminary_rally_scope_version"] == "primary_gpu_rally_mask_v1"
        && rallies["primary_ball_job_id"] == touches["primary_ball_job_id"]
        && rallies["primary_rally_mask_sha256"] == touches["primary_rally_mask_sha256"]
        && rallies["preliminary_rally_scope_applied"] == touches["preliminary_rally_scope_applied"]
        && rallies["schema"] == "volley-native-cpu-rally-proposals/1"
        && rallies["state"] == "provisional_rally_segments"
        && rallies["court_contact_context_version"] == "not_computed_primary_gpu_v1"
        && rallies["ground_boundary_version"] == volley_core::motion::GROUND_DETECTOR_VERSION
        && rallies["materialization_version"] == "primary_detector_contacts_v6"
        && rallies["rally_score_version"] == volley_core::rally_score::RALLY_SCORE_VERSION
        && rallies["team_side_version"] == volley_core::court_geometry::TEAM_SIDE_VERSION
        && rallies["ball_tracking_policy"] == crate::cpu_retrack::ball_track::LOCAL_POLICY
        && touches["leading_ball_rally_starts"] == rallies["leading_ball_rally_starts"]
        && touches["leading_ball_min_score"] == rallies["leading_ball_min_score"]
        && rallies["rally_run_id"] == rally
        && rallies["source_replay_id"] == replay
        && rallies["source_replay_sha256"] == track["sha256"]
        && rallies["source_touch_id"] == touch
        && rallies["source_touch_sha256"] == touches["sha256"]
        && rallies["court_revision"] == touches["court_revision"]
        && rallies["project_id"] == request.project_id
        && rallies["video"] == request.video
        && rallies["settings"] == json!(request.post.rallies))
    .then_some(rallies)
}

pub(super) fn cpu_lineage_valid(project: &Path, request: &StartRequest, saved: &Value) -> bool {
    let Some(track) = reusable_tracking(project, request, saved) else {
        return false;
    };
    let Some(touches) = reusable_touches(project, request, saved, &track) else {
        return false;
    };
    saved["cpu_runs"]["tracking"] == track["replay_id"]
        && reusable_rallies(project, request, saved, &track, &touches).is_some()
}
// Changing the original-video 30 FPS source and detector-to-pose alignment
// together must invalidate both earlier GPU evidence versions.
pub(super) const RFDETR_GPU_MODEL_STACK: &str =
    "vballnet_rfdetr_medium_f6b2a35e_adaptive_batch_fp16_fp32_original30_direct_model_pixels_bytetrack_lowconf_v11";

pub(super) fn zero_copy_requested() -> bool {
    matches!(
        std::env::var("VOLLEY_ZERO_COPY_PRIMARY").ok().as_deref(),
        None | Some("1") | Some("true")
    )
}

pub(super) fn requested_gpu_model_stack(detector: DetectorVariant) -> &'static str {
    match detector {
        DetectorVariant::RfDetrMedium => RFDETR_GPU_MODEL_STACK,
        DetectorVariant::RfDetrLarge => {
            "vballnet_rfdetr_large_da7f1bc1_original30_direct_model_pixels_bytetrack_lowconf_v9"
        }
    }
}

pub(super) fn rally_pipeline_enabled(request: &StartRequest) -> bool {
    request.gpu.pose_enabled && request.mode.allows_gpu_execution()
}
pub(super) fn compatible_version(saved: &Value, request: &StartRequest, identity: &Value) -> bool {
    saved["schema"] == SCHEMA
        && saved["analysis_range"] == json!(request.analysis_range)
        && saved["gpu_model_stack"] == requested_gpu_model_stack(request.gpu.person_detector)
        && (!request.gpu.pose_enabled || request.mode == PipelineMode::Post || saved["gpu_jobs"]["pose"].is_null())
        && saved["project_id"] == request.project_id
        && saved["video"] == request.video
        && decode_profiles(saved["profile"]["gpu"].clone(), empty_profile())
            .is_ok_and(|(mut gpu, _)| {
                gpu.parallel_rally_poses = request.gpu.parallel_rally_poses;
                json!(gpu) == json!(request.gpu)
            })
        // Older pipeline status files can predate the source_identity field;
        // the fusion and both GPU manifests are always validated separately.
        && (saved["source_identity"].is_null() || saved["source_identity"] == *identity)
}
pub(super) fn deleted_launch(names: &Value, id: &str, saved: &Value) -> bool {
    names[format!("hidden_launch:{id}")] == true
        || saved["queue_id"].as_str().is_some_and(|queue| {
            names[format!("hidden_launch:{queue}")] == true
                || names[format!("hidden_post:{queue}")] == true
        })
        || saved["source_launch_id"]
            .as_str()
            .is_some_and(|parent| names[format!("hidden_launch:{parent}")] == true)
}

fn latest_deleted_video_start(
    root: &Path,
    project: &str,
    video: &str,
    names: &Value,
) -> Option<u64> {
    names
        .as_object()?
        .iter()
        .filter(|(_, value)| **value == true)
        .filter_map(|(key, _)| key.strip_prefix("hidden_launch:").filter(|id| valid_id(id)))
        .filter_map(|id| read_queue_rows(root, project, id).ok())
        .flatten()
        .filter(|row| row["video"] == video)
        .filter_map(|row| row["started_ms"].as_u64())
        .max()
}

pub(crate) fn unfinished_pipeline_videos(
    project_root: &Path,
    project: &str,
    deleting: &str,
) -> Result<BTreeSet<String>, ApiError> {
    let root = project_root.join("native_studio_pipelines");
    let names = storage::read_json(&project_root.join("native_analysis_names.json"))?
        .unwrap_or_else(|| json!({}));
    let mut videos = BTreeSet::new();
    let mut checked = 0;
    for entry in fs::read_dir(&root)
        .map_err(|e| storage::internal(format!("Read checkpoint owners: {e}")))?
    {
        let entry = entry.map_err(|e| storage::internal(format!("Read checkpoint owner: {e}")))?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) || id == deleting {
            continue;
        }
        checked += 1;
        if checked > MAX_PIPELINES {
            return Err(storage::conflict("Too many checkpoint owners"));
        }
        let Ok(path) = status_path(&root, &id) else {
            continue;
        };
        let Ok(row) = read(&path) else { continue };
        if row["schema"] != SCHEMA
            || row["project_id"] != project
            || row["id"] != id
            || row["queue_id"] == deleting
            || row["status"] == "complete"
            || deleted_launch(&names, &id, &row)
        {
            continue;
        }
        if let Some(video) = row["video"]
            .as_str()
            .filter(|video| storage::video_name(video).is_ok())
        {
            videos.insert(video.to_owned());
        }
    }
    Ok(videos)
}

pub(super) fn same_preparation(saved: &Value, current: &Value, range: &Value) -> bool {
    current["court_revision"].is_string()
        && current["original_source"]["sha256"].is_string()
        && saved["court_revision"] == current["court_revision"]
        && saved["analysis_range"] == *range
        && saved["source_identity"] == current["source_identity"]
        && saved["original_source"] == current["original_source"]
}

pub(super) fn find_reusable(
    state: &AppState,
    request: &StartRequest,
    identity: &Value,
    current_id: &str,
    rally_blocks: bool,
    current: &Value,
) -> ExistingVersions {
    let mut matches = ExistingVersions::default();
    let baseline = request.baseline.as_ref();
    let fresh = matches!(baseline, Some(AnalysisBaseline::Fresh));
    let Ok(root) = folder(state, &request.project_id, false) else {
        return matches;
    };
    let Ok(directory) = fs::read_dir(&root) else {
        return matches;
    };
    let mut paths = Vec::new();
    for item in directory {
        let Ok(item) = item else {
            return ExistingVersions::default();
        };
        let id = item.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) || id == current_id {
            continue;
        }
        if paths.len() >= MAX_PIPELINES {
            return ExistingVersions::default();
        }
        let modified = item.metadata().and_then(|m| m.modified()).ok();
        paths.push((modified, id));
    }
    paths.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let project = projects::project_root(state).join(&request.project_id);
    let Ok(names) = storage::read_json(&project.join("native_analysis_names.json")) else {
        return matches;
    };
    let names = names.unwrap_or_else(|| json!({}));
    let deleted_before =
        latest_deleted_video_start(&root, &request.project_id, &request.video, &names);
    // Real execution validates the court snapshot before attempting reuse.
    // In synthetic version tests, the optional source store is absent.
    let court_revision =
        crate::video_edits::court_snapshot(state, &request.project_id, &request.video)
            .ok()
            .flatten()
            .map(|court| court.revision);
    for (_, id) in paths {
        let Ok(file) = status_path(&root, &id) else {
            continue;
        };
        let Ok(saved) = read(&file) else {
            continue;
        };
        if deleted_launch(&names, &id, &saved)
            || deleted_before.is_some_and(|cutoff| {
                saved["started_ms"]
                    .as_u64()
                    .is_none_or(|start| start <= cutoff)
            })
        {
            continue;
        }
        let selected = match baseline {
            None => true,
            Some(AnalysisBaseline::Launch(key)) => saved["queue_id"] == key.as_str(),
            Some(AnalysisBaseline::Run(key)) => saved["postprocessing_id"] == key.as_str(),
            Some(AnalysisBaseline::Fusion(key)) => saved["analysis_id"] == key.as_str(),
            Some(AnalysisBaseline::Gpu(key)) => ["ball", "players"]
                .iter()
                .any(|&stage| saved["gpu_jobs"][stage] == key.as_str()),
            Some(AnalysisBaseline::Fresh) => true,
        };
        if !selected {
            continue;
        }
        if saved["id"] != id
            || saved["schema"] != SCHEMA
            || saved["project_id"] != request.project_id
            || saved["video"] != request.video
        {
            continue;
        }
        let prepared = same_preparation(&saved, current, &current["analysis_range"]);
        if fresh {
            matches.video |= prepared;
            if saved["court_revision"].is_string() {
                return matches;
            }
            continue;
        }
        let mut saved = saved;
        stage_files::prepare_comparison(&mut saved, current);
        matches.video |= prepared && stage_files::matches_stage(&saved, current, "video");
        let keys = current;
        if saved["analysis_range"] != json!(request.analysis_range)
            || saved["source_identity"] != *identity
            || saved["original_source"] != current["original_source"]
            || !stage_files::matches_stage(&saved, keys, "ball")
        {
            continue;
        }
        if matches.ball.is_none()
            && saved["gpu_jobs"]["ball"].as_str().is_some_and(valid_id)
            && saved["profile"]["gpu"]["stride"] == request.gpu.stride
        {
            matches.ball = Some(saved.clone());
        }
        if !stage_files::matches_stage(&saved, keys, "players") {
            continue;
        }
        let complete_gpu = gpu_lineage_valid(&project, request, identity, &saved);
        let recoverable_pose = request.gpu.pose_enabled
            && saved["gpu_jobs"]["pose"].is_null()
            && matches!(
                saved["status"].as_str(),
                Some("failed" | "cancelled" | "interrupted")
            )
            && {
                let mut without_pose = request.clone();
                without_pose.gpu.pose_enabled = false;
                gpu_lineage_valid(&project, &without_pose, identity, &saved)
            };
        if saved["id"] != id
            || (saved["rally_block_pipeline"].as_bool().unwrap_or(false) != rally_blocks)
            || !compatible_version(&saved, request, identity)
            || !(complete_gpu || recoverable_pose)
            || saved["gpu_rally_mask"]["ground_detector"]["court_revision"] != json!(court_revision)
        {
            continue;
        }
        if complete_gpu
            && stage_files::matches_stage(&saved, keys, "publish")
            && stage_files::matches_stage(&saved, keys, "identity")
            && saved["status"] == "complete"
            && saved["pipeline_complete"] == true
            && decode_profiles(
                saved["profile"]["gpu"].clone(),
                saved["profile"]["post"].clone(),
            )
            .is_ok_and(|(_, post)| json!(post) == json!(request.post))
            && saved["court_revision"] == json!(court_revision)
            && cpu_lineage_valid(&project, request, &saved)
        {
            matches.gpu = Some(saved.clone());
            matches.full = Some(saved);
            return matches;
        }
        if matches.gpu.is_none() {
            matches.gpu = Some(saved);
        }
    }
    matches
}

/// Resolve a user-selected fusion against the valid GPU pipeline that
/// created it. CPU runs must never silently choose a different GPU source.
pub(super) fn selected_gpu(
    state: &AppState,
    request: &StartRequest,
    identity: &Value,
    analysis_id: &str,
) -> Result<Value, String> {
    let root = folder(state, &request.project_id, false).map_err(reason)?;
    let project = projects::project_root(state).join(&request.project_id);
    if let Ok(entries) = fs::read_dir(&root) {
        let mut checked = 0_usize;
        for entry in entries {
            let entry = entry.map_err(|e| format!("Чтение GPU-версии: {e}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !valid_id(&name) {
                continue;
            }
            checked += 1;
            if checked > MAX_PIPELINES {
                return Err("Слишком много сохранённых GPU-версий".into());
            }
            let Ok(file) = status_path(&root, &name) else {
                continue;
            };
            let Ok(saved) = read(&file) else {
                continue;
            };
            if saved["schema"] != SCHEMA
                || saved["project_id"] != request.project_id
                || saved["video"] != request.video
                || saved["analysis_id"] != analysis_id
                || saved["source_identity"] != *identity
            {
                continue;
            }
            let Ok((gpu, _)) = decode_profiles(saved["profile"]["gpu"].clone(), empty_profile())
            else {
                continue;
            };
            let mut scoped = request.clone();
            scoped.gpu = gpu;
            scoped.analysis_range = serde_json::from_value(saved["analysis_range"].clone())
                .ok()
                .flatten();
            if gpu_lineage_valid(&project, &scoped, identity, &saved) {
                return Ok(saved);
            }
        }
    }
    // Fusion snapshots can also originate from the standalone native GPU API,
    // without a Studio pipeline status. Accept that exact source only after
    // validating every immutable GPU manifest and its SHA-256 references.
    let fusion = saved_stage(&project, "native_gpu_fusions", analysis_id, "frames.jsonl")
        .ok_or("Выбранный GPU-анализ не найден")?;
    if fusion["schema"] != "volley-native-gpu-fusion/1"
        || fusion["state"] != "raw_candidates_fused"
        || fusion["fusion_id"] != analysis_id
        || fusion["project_id"] != request.project_id
        || fusion["video"] != request.video
        || fusion["source_identity"] != *identity
        || fusion["fps"] != 30
    {
        return Err("Fusion не принадлежит выбранному видео или исходник изменился".into());
    }
    let ball = require_id(&fusion["sources"]["vballnet"], "job_id")?;
    let players = require_id(&fusion["sources"]["person_pose"], "job_id")?;
    let mut stride = None;
    let mut person_detector = DetectorVariant::default();
    let player_stride = fusion["player_sampling_period_frames"]
        .as_u64()
        .filter(|step| (1..=30).contains(step))
        .ok_or("Неверный шаг определения игроков в сохранённом GPU-анализе")?;
    for (model, id, source) in [
        ("ball", ball.as_str(), "vballnet"),
        ("players", players.as_str(), "person_pose"),
    ] {
        let raw = saved_stage(&project, "native_gpu_runs", id, "detections.jsonl")
            .ok_or("Не найден исходный GPU-результат для Fusion")?;
        let current_stride = raw["stride"]
            .as_u64()
            .filter(|s| (1..=9).contains(s))
            .ok_or("Неверный шаг исходного GPU-анализа")?;
        if !volley_core::contracts::gpu_manifest(
            &raw,
            &request.project_id,
            &request.video,
            id,
            model,
        ) || raw["source_identity"] != *identity
            || raw["analysis_range"] != fusion["analysis_range"]
            || raw["sha256"] != fusion["sources"][source]["sha256"]
            || (model == "players" && raw["person_sampling_period_frames"] != player_stride)
            || stride.is_some_and(|s| s != current_stride)
        {
            return Err("GPU-источник выбранной версии повреждён или не совпадает".into());
        }
        if model == "players" {
            person_detector = raw["person_pipeline"]
                .as_str()
                .and_then(DetectorVariant::from_pipeline_tag)
                .unwrap_or_default();
        }
        stride = Some(current_stride);
    }
    Ok(json!({
        "analysis_id": analysis_id,
        "gpu_jobs": {"ball":ball,"players":players},
        "analysis_range":fusion["analysis_range"],
        "id": analysis_id,
        // Standalone GPU manifests preserve the player sampling period.
        "profile": {"gpu": {"stride":stride.unwrap_or(9),
            "person_detector":person_detector,"pose_stride":player_stride,
            "gpu_memory_limit_mb":0,"cpu_threads":8}}
    }))
}

pub(super) fn saved_servers(path: &Path, status: &Value) -> Option<(usize, usize)> {
    let project = path.parent()?.parent()?.parent()?;
    let id = status["cpu_runs"]["touches"].as_str()?;
    let manifest = saved_stage(
        project,
        "native_cpu_touch_runs",
        id,
        "preliminary_rallies.json",
    )?;
    if manifest["touch_id"] != id
        || manifest["video"] != status["video"]
        || manifest["project_id"] != status["project_id"]
    {
        return None;
    }
    let dir = project.join("native_cpu_touch_runs").join(id);
    let bytes =
        fs::read(storage::safe_file(&dir, "preliminary_rallies.json", 16 * 1024 * 1024).ok()?)
            .ok()?;
    if manifest["preliminary_rally_sha256"] != format!("{:x}", Sha256::digest(&bytes)) {
        return None;
    }
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    let rows = &data["initial_serve_proposals"];
    let total = rows.as_array()?.len();
    (manifest["initial_serve_proposal_count"] == total)
        .then(|| (cpu_touches::assigned_servers(rows), total))
}
