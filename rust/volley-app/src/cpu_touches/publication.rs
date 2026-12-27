use super::*;

pub(crate) fn published_touch_settings(
    requested: Option<TouchSettings>,
) -> Result<TouchSettings, String> {
    let mut settings = requested.unwrap_or_default().validate()?;
    settings.algorithm = TouchAlgorithm::BallTrajectory;
    settings.require_pose = false;
    Ok(settings)
}

pub(crate) fn process(state: &AppState, req: &TouchRequest) -> Result<Value, ApiError> {
    process_with_ball_scope_and_rally_settings(
        state,
        req,
        &[],
        volley_core::rally_reconstruction::RallySettings::default(),
    )
}

fn process_with_ball_scope_and_rally_settings(
    state: &AppState,
    req: &TouchRequest,
    rally_starts: &[u64],
    rally_settings: volley_core::rally_reconstruction::RallySettings,
) -> Result<Value, ApiError> {
    process_with_ball_scope_and_rally_settings_report(
        state,
        req,
        rally_starts,
        rally_settings,
        None,
        None,
        None,
        None,
        None,
    )
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn attribute_primary_with_progress_cancel(
    state: &AppState,
    req: &TouchRequest,
    rally_settings: volley_core::rally_reconstruction::RallySettings,
    scope: &PrimaryRallyScope,
    stabilized: &StabilizedReplay,
    ground: &ground_stage::PrimaryTouchDetection,
    report: &mut TouchProgress<'_>,
    cancel: &AtomicBool,
) -> Result<Value, ApiError> {
    process_with_ball_scope_and_rally_settings_report(
        state,
        req,
        &[],
        rally_settings,
        Some(scope),
        Some(stabilized),
        Some(ground),
        Some(report),
        Some(cancel),
    )
}

#[expect(clippy::too_many_arguments)]
fn process_with_ball_scope_and_rally_settings_report(
    state: &AppState,
    req: &TouchRequest,
    rally_starts: &[u64],
    rally_settings: volley_core::rally_reconstruction::RallySettings,
    primary_scope: Option<&PrimaryRallyScope>,
    stabilized: Option<&StabilizedReplay>,
    ground: Option<&ground_stage::PrimaryTouchDetection>,
    mut report: Option<&mut TouchProgress<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<Value, ApiError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(storage::conflict("cancelled"));
    }
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Touch recalculation requires an isolated working directory",
        ));
    }
    storage::project_id(&req.project_id)?;
    storage::video_name(&req.video)?;
    if !opaque_id(&req.replay_id) {
        return Err(storage::bad_request("Invalid CPU track replay ID"));
    }
    let settings = published_touch_settings(req.settings).map_err(storage::bad_request)?;
    let rally_settings = rally_settings.validate().map_err(storage::bad_request)?;

    let _guard = project_guard::write_guard(state, &req.project_id)?;
    let project = projects::existing_project(state, &req.project_id)?;
    if !project["videos"]
        .as_array()
        .is_some_and(|v| v.iter().any(|name| name.as_str() == Some(&req.video)))
    {
        return Err(storage::bad_request("Video not present in project"));
    }
    let plan = preparation::plan_for_run(
        state,
        &req.project_id,
        &req.video,
        "native_cpu_replays",
        &req.replay_id,
    )?;
    let prepared = plan
        .ready_path()
        .ok_or_else(|| storage::bad_request("Prepared video unavailable"))?;
    let (size, mtime) = inference_stream::source_stamp(prepared).map_err(storage::bad_request)?;
    let dimensions = volley_media::probe(prepared).map_err(storage::bad_request)?;
    if !(64..=16384).contains(&dimensions.width)
        || !(64..=16384).contains(&dimensions.height)
        || plan.identity.fps != 30
    {
        return Err(storage::bad_request(
            "CPU Touch requires 30-fps prepared media dimensions",
        ));
    }
    let court_calibration = video_edits::court_snapshot(state, &req.project_id, &req.video)?;
    let training_examples = training_samples::touch_examples(state)?;
    let project_dir = projects::project_root(state).join(&req.project_id);
    safe_folder(&project_dir).map_err(storage::bad_request)?;
    let replay_root = project_dir.join("native_cpu_replays");
    safe_folder(&replay_root).map_err(storage::bad_request)?;
    let replay_dir = replay_root.join(&req.replay_id);
    safe_folder(&replay_dir).map_err(storage::bad_request)?;
    let manifest_file = safe_file(&replay_dir, "manifest.json", MAX_MANIFEST_BYTES)
        .map_err(storage::bad_request)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(manifest_file)
            .map_err(|e| storage::internal(format!("Read CPU tracking manifest: {e}")))?,
    )
    .map_err(|e| storage::bad_request(format!("Invalid tracking manifest: {e}")))?;
    volley_media::preparation::verify_source_provenance(&plan.source, &manifest["original_source"])
        .map_err(storage::conflict)?;
    if manifest["schema"] != "volley-native-cpu-tracking/1"
        || manifest["state"] != "provisional_tracklets_rebuilt"
        || manifest["project_id"].as_str() != Some(&req.project_id)
        || manifest["replay_id"].as_str() != Some(&req.replay_id)
        || manifest["video"].as_str() != Some(&req.video)
        || manifest["fps"] != 30
        || manifest["file"] != "tracked_frames.jsonl"
        || manifest["track_ids_provisional"] != true
        || manifest["athlete_identities_confirmed"] != false
        || manifest["touches_confirmed"] != false
        || manifest["cpu_processing_complete"] != false
        || manifest["source_identity"] != json!({"bytes":size,"mtime_ns":mtime})
    {
        return Err(storage::bad_request(
            "CPU tracked frames are incompatible with source video",
        ));
    }
    let frames = manifest["frames"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 48 * 3600 * 30)
        .ok_or_else(|| storage::bad_request("Invalid CPU tracked frame count"))?;
    let saved_scope =
        if primary_scope.is_none() && manifest["player_frame_scope_ball_job_id"].is_string() {
            let status = json!({
                "gpu_jobs":{"ball":manifest["player_frame_scope_ball_job_id"]},
                "gpu_rally_mask_sha256":manifest["player_frame_scope_sha256"],
                "original_source":manifest["original_source"],
                "analysis_range":manifest["analysis_range"]
            });
            Some(
                crate::studio_pipeline::load_primary_rally_scope(state, &req.project_id, &status)
                    .map_err(storage::bad_request)?
                    .0,
            )
        } else {
            None
        };
    let primary_scope = primary_scope.or(saved_scope.as_ref());
    let primary_intervals = primary_scope
        .map(|scope| align_primary_intervals(&scope.intervals, scope.source_frames, frames))
        .transpose()
        .map_err(storage::bad_request)?;
    let mut primary_starts = vec![0];
    if let Some(intervals) = &primary_intervals {
        primary_starts.extend(intervals.iter().map(|(start, _)| *start).filter(|v| *v > 0));
    }
    let rally_starts = if primary_scope.is_some() {
        primary_starts.as_slice()
    } else {
        rally_starts
    };
    if let Some(update) = report.as_deref_mut() {
        let scoped_frames = primary_intervals
            .as_deref()
            .map(|intervals| intervals.iter().map(|(start, end)| end - start + 1).sum())
            .unwrap_or(frames);
        update(0, scoped_frames, 0, 0).map_err(storage::internal)?;
    }
    let sha = manifest["sha256"]
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| storage::bad_request("Tracked-frame checksum missing"))?
        .to_owned();
    let source = safe_file(&replay_dir, "tracked_frames.jsonl", MAX_INPUT_BYTES)
        .map_err(storage::bad_request)?;
    let local_cancel = AtomicBool::new(false);
    let owned_stabilized;
    let stabilized = match stabilized {
        Some(value) => value,
        None => {
            owned_stabilized = load_primary_replay(
                state,
                &req.project_id,
                &req.video,
                &req.replay_id,
                cancel.unwrap_or(&local_cancel),
            )
            .map_err(storage::bad_request)?;
            &owned_stabilized
        }
    };
    {
        if stabilized.source_sha256 != sha
            || stabilized.motion.points.len() as u64 != frames
            || stabilized.replay_id != req.replay_id
            || stabilized.project_root != project_dir
        {
            return Err(storage::conflict(
                "Ball Stabilizer does not match this CPU replay",
            ));
        }
    }
    let saved_ground = saved_scope
        .as_ref()
        .map(|scope| {
            ground_stage::prepare_touch_detection(
                state,
                req,
                stabilized,
                scope,
                cancel.unwrap_or(&local_cancel),
            )
        })
        .transpose()
        .map_err(storage::bad_request)?;
    let ground = ground.or(saved_ground.as_ref());
    let fusion_id = manifest["source_fusion_id"]
        .as_str()
        .filter(|id| opaque_id(id))
        .ok_or_else(|| storage::bad_request("Touch replay has no valid GPU fusion lineage"))?
        .to_owned();
    let output_root = project_dir.join("native_cpu_touch_runs");
    match fs::symlink_metadata(&output_root) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(storage::bad_request("Unsafe native touch run root"))
        }
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&output_root)
            .map_err(|e| storage::internal(format!("Create native Touch runs folder: {e}")))?,
        Err(e) => {
            return Err(storage::internal(format!(
                "Check native Touch runs root: {e}"
            )))
        }
    }
    let touch_id = Uuid::new_v4().simple().to_string();
    let folder = output_root.join(&touch_id);
    fs::create_dir(&folder)
        .map_err(|e| storage::internal(format!("Create Touch run folder: {e}")))?;
    let result = (|| -> Result<Value, String> {
        let part = folder.join("touch_candidates.jsonl.partial");
        let pose_requested = req.pose_classification
            || settings.require_pose
            || settings.algorithm == TouchAlgorithm::PoseMotion
            || native_preview_pose::source_info(&project_dir, &fusion_id)?.is_some();
        let training_sha = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&training_examples).map_err(|e| e.to_string())?)
        );
        let pose_info = if pose_requested {
            native_preview_pose::source_info(&project_dir, &fusion_id)?
        } else {
            None
        };
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let preliminary = if let Some(intervals) = &primary_intervals {
            intervals.clone()
        } else {
            let continuous = crate::cpu_retrack::ball_track::continuous_intervals_from_positions(
                &stabilized.motion.points,
                crate::cpu_retrack::ball_track::CONTINUOUS_MIN_SECONDS,
            )?;
            crate::cpu_retrack::ball_track::filter_short_rallies(
                crate::cpu_retrack::ball_track::merge_continuous_intervals(
                    &continuous,
                    crate::cpu_retrack::ball_track::CONTINUOUS_MERGE_SECONDS,
                )?,
            )
        };
        let preliminary_scope_applied = true;
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let mut checked_progress = |done, total, classified, assigned| {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            if let Some(report) = report.as_deref_mut() {
                report(done, total, classified, assigned)?;
            }
            Ok(())
        };
        let persisted = {
            let (path, file_sha) = verified_ball_trajectory(
                &project_dir,
                &stabilized.summary(),
                &req.project_id,
                &req.video,
                &req.replay_id,
                &sha,
                frames,
            )?;
            let motion = read_canonical_ball_motion(
                &path,
                &file_sha,
                frames,
                stabilized.motion.confidence_frames,
                stabilized.motion.observed_frames,
            )?;
            StabilizedReplay {
                motion,
                source_sha256: sha.clone(),
                algorithm_version: stabilized.algorithm_version.clone(),
                settings: stabilized.settings,
                artifact_id: stabilized.artifact_id.clone(),
                trajectory_sha256: file_sha,
                frames,
                project_root: project_dir.clone(),
                replay_id: req.replay_id.clone(),
                continuity: stabilized.continuity,
            }
        };
        if let Some(stage) = ground {
            if stage.summary["source_trajectory_sha256"] != stabilized.trajectory_sha256
                || stage.summary["court_revision"]
                    != json!(court_calibration.as_ref().map(|c| c.revision.as_str()))
                || stage.summary["width"] != dimensions.width
                || stage.summary["height"] != dimensions.height
            {
                return Err("Ground Detector input changed before Touch refinement".into());
            }
        }
        let (digest, events, raw) = detect_stream_with_pose(
            &source,
            &part,
            &sha,
            frames,
            dimensions.width,
            dimensions.height,
            settings,
            manifest["interpolate_players"].as_bool().unwrap_or(true),
            pose_requested.then_some((
                project_dir.as_path(),
                fusion_id.as_str(),
                manifest["interpolate_pose"].as_bool().unwrap_or(true),
            )),
            court_calibration
                .as_ref()
                .and_then(|value| value.transform.as_ref()),
            court_calibration.as_ref().and_then(|value| value.net),
            &training_examples,
            None,
            Some(&persisted),
            ground,
            rally_starts,
            preliminary_scope_applied.then_some(preliminary.as_slice()),
            Some(&mut checked_progress),
            cancel,
        )?;
        if inference_stream::source_stamp(prepared)? != (size, mtime) {
            return Err("Prepared source changed during CPU Touch replay".into());
        }
        if pose_requested
            && native_preview_pose::source_info(&project_dir, &fusion_id)? != pose_info
        {
            return Err("Pose evidence changed during CPU Touch replay".into());
        }
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        fs::rename(part, folder.join(OUTPUT_FILE))
            .map_err(|e| format!("Publish motion-gated Touch events: {e}"))?;
        let mut record = json!({
            "schema":"volley-native-cpu-touch-proposals/1",
            "state":"motion_gated_touch_proposals",
            "project_id":req.project_id,
            "video":req.video,
            "touch_id":touch_id,
            "source_replay_id":req.replay_id,
            "source_replay_sha256":sha,
            "source_identity":{"bytes":size,"mtime_ns":mtime},
            "original_source":manifest["original_source"],
            "analysis_range":manifest["analysis_range"],
            "width":dimensions.width,"height":dimensions.height,"fps":30,
            "frames":frames,
            "settings":settings,
            "ball_tracking_policy":if primary_scope.is_some() || rally_starts.is_empty() {
                crate::cpu_retrack::ball_track::LOCAL_POLICY
            } else {
                crate::cpu_retrack::ball_track::POLICY
            },
            "leading_ball_rally_starts":if primary_scope.is_some() {json!([])} else {json!(rally_starts)},
            "leading_ball_min_score":settings.min_ball_score,
            "interpolate_players":manifest["interpolate_players"].as_bool().unwrap_or(true),
            "court_revision":court_calibration.as_ref().map(|c| &c.revision),
            "court_context_enabled":court_calibration.is_some(),
            "motion_supported_proposals_before_dedup":raw,
            "touch_candidates":events,
            "method":match settings.algorithm {
                TouchAlgorithm::PoseMotion => "vballnet_trajectory_body_contact_v12",
                TouchAlgorithm::Legacy => "vballnet_gravity_player_geometry_pose_contact_v11",
                TouchAlgorithm::BallTrajectory => "vballnet_touch_detector_v10",
            },
            "trajectory_detector_version":ground.map(|stage| stage.trajectory_detector_version.as_str()).unwrap_or(volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION),
            "pose_classification_requested":pose_requested,
            "human_training_example_count":training_examples.len(),
            "human_training_touch_sha256":training_sha,
            "pose_source_fusion_id": if pose_requested {json!(fusion_id)} else {Value::Null},
            "pose_source":pose_info.as_ref().map(|(id, sha, stride)| json!({"pose_run_id":id,"sha256":sha,"stride":stride})),
            "body_trajectory_intersection_required":settings.require_pose,
            "ball_source_switch_guard":true,
            "file":OUTPUT_FILE,
            "sha256":digest,
            "contacts_authoritatively_confirmed":false,
            "athlete_identities_verified":false,
            "action_technique_classification_complete":false,
            "automatic_action_predictions_enabled":true,
            "automatic_action_prediction_method":if pose_requested {
                volley_core::pose_classification::ACTION_PREDICTION_POLICY_VERSION
            } else { "unknown_touch_no_pose" },
            "cpu_processing_complete":false,
        });
        record["primary_touch_detector_reused"] =
            json!(ground.is_some_and(|stage| stage.summary["primary_breaks_reused"] == true));
        if let Some(stage) = ground {
            record["ground_detector"] = stage.summary.clone();
        }
        record["ball_stabilizer"] = stabilized.summary();
        let serve_proposals_file = folder.join("initial_serve_proposals.partial.json");
        let mut surface_data: Value = serde_json::from_slice(
            &fs::read(&serve_proposals_file)
                .map_err(|e| format!("Read initial serve proposals: {e}"))?,
        )
        .map_err(|e| format!("Invalid initial serve proposals: {e}"))?;
        fs::remove_file(&serve_proposals_file)
            .map_err(|e| format!("Remove temporary serve proposals: {e}"))?;
        let serve_proposals = surface_data["initial_serve_proposals"].take();
        let ground_contacts = surface_data["ground_contacts"].take();
        let net_contacts = surface_data["net_contacts"].take();
        record["initial_serve_attribution_version"] = json!(INITIAL_SERVE_ATTRIBUTION_VERSION);
        record["touch_side_attribution_version"] =
            json!(court_touch::TOUCH_SIDE_ATTRIBUTION_VERSION);
        record["ground_detector_version"] = ground
            .map(|stage| stage.summary["version"].clone())
            .unwrap_or_else(|| json!(volley_core::motion::GROUND_DETECTOR_VERSION));
        record["terminal_net_return_version"] =
            json!(volley_core::motion::TERMINAL_NET_RETURN_VERSION);
        record["ground_contact_count"] = json!(ground_contacts.as_array().map_or(0, Vec::len));
        record["net_contact_count"] = json!(net_contacts.as_array().map_or(0, Vec::len));
        record["servers_assigned"] = json!(assigned_servers(&serve_proposals));
        record["initial_serve_proposal_count"] =
            json!(serve_proposals.as_array().map_or(0, Vec::len));
        let preliminary_data = json!({
            "initial_serve_proposals":serve_proposals,
            "ground_contacts":ground_contacts,
            "net_contacts":net_contacts,
            "schema":"volley-native-preliminary-continuous-rallies/1",
            "source_replay_id":req.replay_id,
            "source_replay_sha256":sha,
            "frames":frames,
            "settings":rally_settings,
            "min_ball_score":settings.min_ball_score,
            "min_trajectory_seconds":crate::cpu_retrack::ball_track::CONTINUOUS_MIN_SECONDS,
            "merge_gap_seconds":crate::cpu_retrack::ball_track::CONTINUOUS_MERGE_SECONDS,
            "rally_intervals":preliminary,
            "primary_ball_job_id":primary_scope.map(|scope| scope.ball_job_id.as_str()),
            "primary_rally_mask_sha256":primary_scope.map(|scope| scope.sha256.as_str()),
            "primary_source_frames":primary_scope.map(|scope| scope.source_frames),
        });
        storage::write_json_atomic(&folder.join("preliminary_rallies.json"), &preliminary_data)
            .map_err(|e| format!("Save preliminary ball-only gameplay: {e:?}"))?;
        let preliminary_bytes = fs::read(folder.join("preliminary_rallies.json"))
            .map_err(|e| format!("Read preliminary gameplay checksum: {e}"))?;
        record["preliminary_rally_scope_version"] = json!(if primary_scope.is_some() {
            "primary_gpu_rally_mask_v1"
        } else {
            "coherent_vballnet_motion_v2"
        });
        record["primary_ball_job_id"] =
            json!(primary_scope.map(|scope| scope.ball_job_id.as_str()));
        record["primary_rally_mask_sha256"] =
            json!(primary_scope.map(|scope| scope.sha256.as_str()));
        record["preliminary_rally_scope_applied"] = json!(preliminary_scope_applied);
        record["preliminary_rally_settings"] = json!(rally_settings);
        record["preliminary_rally_file"] = json!("preliminary_rallies.json");
        record["preliminary_rally_sha256"] =
            json!(format!("{:x}", Sha256::digest(&preliminary_bytes)));
        record["preliminary_rally_interval_count"] = json!(preliminary_data["rally_intervals"]
            .as_array()
            .unwrap()
            .len());
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        storage::write_json_atomic(&folder.join("manifest.json"), &record)
            .map_err(|e| format!("Save native Touch manifest: {e:?}"))?;
        Ok(record)
    })();
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            let _ = fs::remove_dir_all(&folder);
            Err(storage::bad_request(error))
        }
    }
}

pub(crate) fn assigned_servers(proposals: &Value) -> usize {
    proposals
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["provisional_track_id"]
                .as_u64()
                .is_some_and(|id| id > 0)
        })
        .count()
}
