use super::*;

pub(super) const BALL_TRAJECTORY_FILE: &str = "trajectory.jsonl";
const BALL_TRAJECTORY_SCHEMA: &str = "volley-native-stabilized-ball-trajectory/1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanonicalBallFrame {
    pub frame: u64,
    pub ball: Option<[f64; 2]>,
    pub interpolated: bool,
    pub rejected: bool,
}

impl CanonicalBallFrame {
    pub(crate) fn validate(&self, expected: u64) -> Result<(), String> {
        if self.frame != expected
            || self.ball.is_some_and(|[x, y]| {
                !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(&x)
                    || y > 1.0
                    || (y < 0.0 && !self.interpolated)
            })
            || (self.interpolated && self.ball.is_none())
        {
            return Err("Invalid canonical Ball Stabilizer trajectory frame".into());
        }
        Ok(())
    }
}

pub(crate) struct StabilizedReplay {
    pub source_sha256: String,
    pub motion: volley_core::ball_interpolation::StabilizedBallMotion,
    pub settings: volley_core::ball_interpolation::BallStabilizerSettings,
    pub artifact_id: String,
    pub trajectory_sha256: String,
    pub frames: u64,
    pub project_root: PathBuf,
    pub replay_id: String,
    pub continuity: Option<volley_core::ball_interpolation::RallyContinuityStats>,
}

impl StabilizedReplay {
    pub(crate) fn summary(&self) -> Value {
        json!({
            "schema":"volley-ball-stabilizer/1",
            "version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "source_replay_sha256":self.source_sha256,
            "source_replay_id":self.replay_id,
            "settings":self.settings,
            "artifact_id":self.artifact_id,
            "trajectory_file":BALL_TRAJECTORY_FILE,
            "trajectory_sha256":self.trajectory_sha256,
            "frames":self.frames,
            "confidence_frames":self.motion.confidence_frames,
            "observed_frames":self.motion.observed_frames,
            "rejected_frames":self.motion.rejected_frames.len(),
            "interpolated_frames":self.motion.interpolated.iter().filter(|&&v| v).count(),
            "continuity":self.continuity
        })
    }
}

pub(crate) fn verified_ball_trajectory(
    project_root: &Path,
    summary: &Value,
    project_id: &str,
    video: &str,
    replay_id: &str,
    replay_sha256: &str,
    frames: u64,
) -> Result<(PathBuf, String), String> {
    let artifact_id = summary["artifact_id"]
        .as_str()
        .filter(|id| opaque_id(id))
        .ok_or("Missing Ball Stabilizer artifact ID")?;
    let expected_sha = summary["trajectory_sha256"]
        .as_str()
        .filter(|sha| volley_core::contracts::sha256(sha))
        .ok_or("Missing canonical ball trajectory SHA")?;
    let version = summary["version"]
        .as_str()
        .ok_or("Missing Ball Stabilizer version")?;
    if summary["schema"] != "volley-ball-stabilizer/1"
        || !matches!(
            version,
            "ball_stabilizer_v1"
                | "ball_stabilizer_v2"
                | "ball_stabilizer_v3"
                | "ball_stabilizer_v4"
                | "ball_stabilizer_v5"
                | "ball_stabilizer_v6"
                | "ball_stabilizer_v7"
                | "ball_stabilizer_v8"
                | "ball_stabilizer_v9"
                | "ball_stabilizer_v10"
                | "ball_stabilizer_v11"
                | "ball_stabilizer_v12"
                | "ball_stabilizer_v13"
                | "ball_stabilizer_v14"
                | "ball_stabilizer_v15"
                | "ball_stabilizer_v16"
                | "ball_stabilizer_v17"
                | "ball_stabilizer_v18"
                | "ball_stabilizer_v19"
                | "ball_stabilizer_v20"
                | "ball_stabilizer_v21"
                | "ball_stabilizer_v22"
                | "ball_stabilizer_v23"
                | "ball_stabilizer_v24"
                | "ball_stabilizer_v25"
                | "ball_stabilizer_v26"
                | "ball_stabilizer_v27"
                | "ball_stabilizer_v28"
                | "ball_stabilizer_v29"
                | "ball_stabilizer_v30"
                | "ball_stabilizer_v31"
        )
        || summary["source_replay_id"] != replay_id
        || summary["source_replay_sha256"] != replay_sha256
        || summary["trajectory_file"] != BALL_TRAJECTORY_FILE
        || summary["frames"].as_u64() != Some(frames)
    {
        return Err("Ball Stabilizer lineage does not match selected replay".into());
    }
    let root = project_root.join("native_cpu_ball_stabilizer");
    safe_folder(&root)?;
    let folder = root.join(artifact_id);
    safe_folder(&folder)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(safe_file(&folder, "manifest.json", MAX_MANIFEST_BYTES)?)
            .map_err(|e| format!("Read canonical ball manifest: {e}"))?,
    )
    .map_err(|e| format!("Parse canonical ball manifest: {e}"))?;
    if manifest["schema"] != BALL_TRAJECTORY_SCHEMA
        || manifest["state"] != "complete"
        || manifest["project_id"] != project_id
        || manifest["video"] != video
        || manifest["artifact_id"] != artifact_id
        || manifest["source_replay_id"] != replay_id
        || manifest["source_replay_sha256"] != replay_sha256
        || manifest["frames"].as_u64() != Some(frames)
        || (if version == "ball_stabilizer_v1" {
            !manifest["algorithm_version"].is_null()
        } else {
            manifest["algorithm_version"] != version
        })
        || manifest["settings"] != summary["settings"]
        || manifest["file"] != BALL_TRAJECTORY_FILE
        || manifest["sha256"] != expected_sha
        || manifest["confidence_frames"] != summary["confidence_frames"]
        || manifest["observed_frames"] != summary["observed_frames"]
        || manifest["rejected_frames"] != summary["rejected_frames"]
        || manifest["interpolated_frames"] != summary["interpolated_frames"]
    {
        return Err("Canonical Ball Stabilizer manifest mismatch".into());
    }
    let path = safe_file(&folder, BALL_TRAJECTORY_FILE, MAX_INPUT_BYTES)?;
    Ok((path, expected_sha.to_owned()))
}

pub(super) fn read_canonical_ball_motion(
    path: &Path,
    sha256: &str,
    frames: u64,
    confidence_frames: usize,
    observed_frames: usize,
) -> Result<volley_core::ball_interpolation::StabilizedBallMotion, String> {
    let mut reader = BoundedReader::open(path)?;
    let mut points = Vec::with_capacity(frames as usize);
    let mut interpolated = Vec::with_capacity(frames as usize);
    let mut rejected_frames = Vec::new();
    for index in 0..frames {
        let line = reader
            .line()?
            .ok_or("Canonical ball trajectory truncated")?;
        let row: CanonicalBallFrame = serde_json::from_slice(&line)
            .map_err(|e| format!("Invalid canonical ball frame: {e}"))?;
        row.validate(index)?;
        points.push(row.ball);
        interpolated.push(row.interpolated);
        if row.rejected {
            rejected_frames.push(index as usize);
        }
    }
    if reader.line()?.is_some() || reader.finish() != sha256 {
        return Err("Canonical Ball Stabilizer SHA or frame count mismatch".into());
    }
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points,
        interpolated,
        rejected_frames,
        flight_refined_frames: Vec::new(),
        confidence_frames,
        observed_frames,
    };
    if motion.observed_frames
        != motion
            .points
            .iter()
            .zip(&motion.interpolated)
            .filter(|(point, inferred)| point.is_some() && !**inferred)
            .count()
    {
        return Err("Canonical Ball Stabilizer observed count mismatch".into());
    }
    Ok(motion)
}

pub(crate) fn write_ball_trajectory(
    folder: &Path,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let part = folder.join("trajectory.jsonl.partial");
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(|e| format!("Create canonical ball trajectory: {e}"))?;
    let mut writer = BufWriter::new(output);
    let mut digest = Sha256::new();
    let rejected: std::collections::HashSet<usize> =
        motion.rejected_frames.iter().copied().collect();
    for (index, point) in motion.points.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let row = CanonicalBallFrame {
            frame: index as u64,
            ball: *point,
            interpolated: motion.interpolated[index],
            rejected: rejected.contains(&index),
        };
        row.validate(index as u64)?;
        let mut line = serde_json::to_vec(&row).map_err(|e| e.to_string())?;
        line.push(b'\n');
        writer
            .write_all(&line)
            .map_err(|e| format!("Write canonical ball frame: {e}"))?;
        digest.update(&line);
    }
    writer
        .flush()
        .map_err(|e| format!("Flush canonical ball trajectory: {e}"))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|e| format!("Sync canonical ball trajectory: {e}"))?;
    drop(writer);
    let checksum = format!("{:x}", digest.finalize());
    fs::rename(&part, folder.join(BALL_TRAJECTORY_FILE))
        .map_err(|e| format!("Publish canonical ball trajectory: {e}"))?;
    Ok(checksum)
}

pub(super) fn persist_stabilized_replay(
    project: &Path,
    source: (&str, &str, &str),
    sha: &str,
    settings: volley_core::ball_interpolation::BallStabilizerSettings,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    let (project_id, video, replay_id) = source;
    let root = project.join("native_cpu_ball_stabilizer");
    fs::create_dir_all(&root).map_err(|e| format!("Create Ball Stabilizer root: {e}"))?;
    safe_folder(&root)?;
    let artifact_id = Uuid::new_v4().simple().to_string();
    let folder = root.join(&artifact_id);
    fs::create_dir(&folder).map_err(|e| format!("Create Ball Stabilizer artifact: {e}"))?;
    let result = (|| -> Result<String, String> {
        let checksum = write_ball_trajectory(&folder, motion, cancel)?;
        let manifest = json!({
            "schema":BALL_TRAJECTORY_SCHEMA,
            "algorithm_version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "state":"complete",
            "project_id":project_id,"video":video,"artifact_id":artifact_id,
            "source_replay_id":replay_id,"source_replay_sha256":sha,
            "settings":settings,"frames":motion.points.len(),
            "file":BALL_TRAJECTORY_FILE,"sha256":checksum,
            "confidence_frames":motion.confidence_frames,
            "observed_frames":motion.observed_frames,
            "rejected_frames":motion.rejected_frames.len(),
            "interpolated_frames":motion.interpolated.iter().filter(|&&v|v).count()
        });
        storage::write_json_atomic(&folder.join("manifest.json"), &manifest)
            .map_err(|e| format!("Write canonical Ball Stabilizer manifest: {e:?}"))?;
        Ok(checksum)
    })();
    match result {
        Ok(sha) => Ok((artifact_id, sha)),
        Err(error) => {
            let _ = fs::remove_dir_all(&folder);
            Err(error)
        }
    }
}

pub(super) fn verified_primary_ball_mask(
    project: &Path,
    replay: &Value,
) -> Result<Option<(PathBuf, Value)>, String> {
    let Some(job) = replay["player_frame_scope_ball_job_id"].as_str() else {
        return Ok(None);
    };
    if !opaque_id(job) {
        return Err("Invalid primary Ball Stabilizer source ID".into());
    }
    let folder = project.join("native_gpu_runs").join(job);
    let mask = safe_file(&folder, "rally_mask.json", PRIMARY_TOUCH_BREAKS_MAX_BYTES)?;
    let bytes = fs::read(mask).map_err(|e| e.to_string())?;
    if replay["player_frame_scope_sha256"] != format!("{:x}", Sha256::digest(&bytes)) {
        return Err("Primary rally mask changed before Ball Stabilizer reuse".into());
    }
    let evidence: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if evidence["ball_job_id"] != job {
        return Err("Incompatible primary Ball Stabilizer artifact".into());
    }
    Ok(Some((folder, evidence)))
}

pub(crate) fn load_primary_ball_trajectory(
    project: &Path,
    replay: &Value,
    frames: u64,
) -> Result<
    (
        volley_core::ball_interpolation::StabilizedBallMotion,
        volley_core::ball_interpolation::BallStabilizerSettings,
    ),
    String,
> {
    let (folder, evidence) = verified_primary_ball_mask(project, replay)?
        .ok_or("Missing canonical Ball Stabilizer source; run the first analysis phase again")?;
    let source = &evidence["mask"]["ball_stabilizer"];
    if source["algorithm"] != volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION {
        return Err("Ball Stabilizer version changed; run the first analysis phase again".into());
    }
    let file_sha = source["trajectory_sha256"]
        .as_str()
        .filter(|sha| volley_core::contracts::sha256(sha))
        .ok_or("Missing primary Ball Stabilizer trajectory checksum")?;
    let source_frames = evidence["mask"]["source_frame_count"]
        .as_u64()
        .filter(|count| (frames..=frames + 8).contains(count))
        .ok_or("Primary Ball Stabilizer frame count mismatch")?;
    let count = |key: &str| {
        source[key]
            .as_u64()
            .filter(|value| *value <= source_frames)
            .map(|value| value as usize)
            .ok_or("Invalid primary Ball Stabilizer frame statistics")
    };
    let settings =
        serde_json::from_value::<volley_core::ball_interpolation::BallStabilizerSettings>(
            source["settings"].clone(),
        )
        .map_err(|e| e.to_string())?;
    settings.validate()?;
    let trajectory = safe_file(&folder, BALL_TRAJECTORY_FILE, MAX_INPUT_BYTES)?;
    let mut motion = read_canonical_ball_motion(
        &trajectory,
        file_sha,
        source_frames,
        count("confidence_frames")?,
        count("observed_frames")?,
    )?;
    motion.points.truncate(frames as usize);
    motion.interpolated.truncate(frames as usize);
    motion
        .rejected_frames
        .retain(|&frame| frame < frames as usize);
    motion.observed_frames = motion
        .points
        .iter()
        .zip(&motion.interpolated)
        .filter(|(point, interpolated)| point.is_some() && !**interpolated)
        .count();
    motion.confidence_frames = motion.observed_frames + motion.rejected_frames.len();
    Ok((motion, settings))
}

pub(crate) fn load_primary_replay(
    state: &AppState,
    project_id: &str,
    video: &str,
    replay_id: &str,
    cancel: &AtomicBool,
) -> Result<StabilizedReplay, String> {
    if !state.writes_enabled {
        return Err("Ball Stabilizer needs an isolated writable runtime".into());
    }
    storage::project_id(project_id).map_err(|e| format!("{e:?}"))?;
    storage::video_name(video).map_err(|e| format!("{e:?}"))?;
    if !opaque_id(replay_id) {
        return Err("Invalid CPU replay ID".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let project = projects::project_root(state).join(project_id);
    safe_folder(&project)?;
    let replay = project.join("native_cpu_replays").join(replay_id);
    safe_folder(&replay)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(safe_file(&replay, "manifest.json", MAX_MANIFEST_BYTES)?)
            .map_err(|e| format!("Read CPU replay manifest: {e}"))?,
    )
    .map_err(|e| format!("Parse CPU replay manifest: {e}"))?;
    let frames = manifest["frames"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 48 * 3600 * 30)
        .ok_or("Invalid replay frame count")?;
    let sha = manifest["sha256"]
        .as_str()
        .filter(|v| volley_core::contracts::sha256(v))
        .ok_or("Invalid replay SHA-256")?
        .to_owned();
    if manifest["schema"] != "volley-native-cpu-tracking/1"
        || manifest["state"] != "provisional_tracklets_rebuilt"
        || manifest["project_id"] != project_id
        || manifest["video"] != video
        || manifest["replay_id"] != replay_id
        || manifest["file"] != "tracked_frames.jsonl"
        || manifest["fps"] != 30
        || manifest["touches_confirmed"] != false
        || manifest["track_ids_provisional"] != true
    {
        return Err("Incompatible CPU replay for Ball Stabilizer".into());
    }
    safe_file(&replay, "tracked_frames.jsonl", MAX_INPUT_BYTES)?;
    let scope = verified_primary_ball_mask(&project, &manifest)?
        .and_then(|(_, evidence)| {
            evidence["mask"].get("merged").map(|intervals| {
                let mask = &evidence["mask"];
                let source_frames = mask["source_frame_count"]
                    .as_u64()
                    .ok_or("Missing primary rally frame count")?;
                let intervals: Vec<(u64, u64)> = serde_json::from_value(intervals.clone())
                    .map_err(|_| "Invalid primary rally continuity intervals")?;
                let intervals = align_primary_intervals(&intervals, source_frames, frames)?;
                let timeout = mask["max_without_touch_frames"].as_u64().unwrap_or(
                    volley_core::rally_reconstruction::RallySettings::default()
                        .max_without_touch_frames,
                );
                Ok::<_, String>((intervals, timeout))
            })
        })
        .transpose()?;
    let (computed, settings) = load_primary_ball_trajectory(&project, &manifest, frames)?;
    let continuity = scope
        .as_ref()
        .map(|(intervals, _)| computed.rally_continuity(intervals, settings))
        .transpose()?;
    let (artifact_id, trajectory_sha256) = persist_stabilized_replay(
        &project,
        (project_id, video, replay_id),
        &sha,
        settings,
        &computed,
        cancel,
    )?;
    let artifact_path = project
        .join("native_cpu_ball_stabilizer")
        .join(&artifact_id)
        .join(BALL_TRAJECTORY_FILE);
    let motion = read_canonical_ball_motion(
        &artifact_path,
        &trajectory_sha256,
        frames,
        computed.confidence_frames,
        computed.observed_frames,
    )?;
    Ok(StabilizedReplay {
        source_sha256: sha,
        motion,
        settings,
        artifact_id,
        trajectory_sha256,
        frames,
        project_root: project,
        replay_id: replay_id.to_owned(),
        continuity,
    })
}

/// Rewrite only the derived TouchFrame working copy. All accepted stabilized
/// positions support the motion hypothesis; the original artifact retains provenance.
pub(super) fn use_stabilized_ball(
    block: &mut [TouchFrame],
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
) {
    for frame in block {
        let index = frame.frame_index as usize;
        let Some([x, y]) = motion.points.get(index).copied().flatten() else {
            frame.selected_ball = None;
            continue;
        };
        if y < 0.0 {
            frame.selected_ball = None;
            continue;
        }
        let (half_w, half_h) = frame.selected_ball.as_ref().map_or((0.005, 0.005), |ball| {
            let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
            ((x2 - x1) * 0.5, (y2 - y1) * 0.5)
        });
        frame.selected_ball = Some(TouchBall {
            source_model: volley_core::touch_pipeline::STABILIZED_BALL_SOURCE.into(),
            score: frame
                .selected_ball
                .as_ref()
                .map_or(f64::from(0.55f32), |ball| ball.score),
            bbox_xyxy_norm: [
                (x - half_w).max(0.0),
                (y - half_h).max(0.0),
                (x + half_w).min(1.0),
                (y + half_h).min(1.0),
            ],
        });
    }
}

/// Postprocessing-only confidence gate. Never changes raw GPU/replay artifacts.
pub(super) fn gate_ball_confidence(frames: &mut [TouchFrame], min_score: f64) {
    for frame in frames {
        if frame
            .selected_ball
            .as_ref()
            .is_some_and(|ball| ball.source_model != "vballnet" || ball.score < min_score)
        {
            frame.selected_ball = None;
        }
    }
}
