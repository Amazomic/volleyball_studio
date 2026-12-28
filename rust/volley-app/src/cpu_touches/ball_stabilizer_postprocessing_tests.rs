use super::*;

#[test]
fn primary_replay_preserves_published_coordinates_even_inside_confirmed_rallies() {
    let project = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let job = "a".repeat(32);
    let id = "b".repeat(32);
    let folder = project.join("native_gpu_runs").join(&job);
    let replay = project.join("native_cpu_replays").join(&id);
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&replay).unwrap();
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points: vec![
            Some([0.2, 0.5]),
            None,
            Some([0.35, 0.6]),
            Some([0.40123456789012345, 0.7]),
            None,
            None,
            None,
            None,
            None,
        ],
        interpolated: vec![false, false, false, true, false, false, false, false, false],
        rejected_frames: vec![1],
        flight_refined_frames: Vec::new(),
        confidence_frames: 3,
        observed_frames: 2,
    };
    let cancel = AtomicBool::new(false);
    let checksum = write_ball_trajectory(&folder, &motion, &cancel).unwrap();
    let evidence = serde_json::to_vec(&json!({
        "ball_job_id":job, "mask":{"source_frame_count":9,"merged":[[0,3]],
        "ball_stabilizer":{"algorithm":"ball_stabilizer_v40",
        "settings":volley_core::ball_interpolation::BallStabilizerSettings::default(),
        "trajectory_sha256":checksum,"confidence_frames":3,"observed_frames":2}}
    }))
    .unwrap();
    fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
    fs::write(replay.join("tracked_frames.jsonl"), b"").unwrap();
    storage::write_json_atomic(&replay.join("manifest.json"),&json!({
        "schema":"volley-native-cpu-tracking/1","state":"provisional_tracklets_rebuilt",
        "project_id":"abc123def456","video":"match.mp4","replay_id":id,
        "file":"tracked_frames.jsonl","fps":30,"frames":9,"sha256":format!("{:x}",Sha256::digest(b"")),
        "touches_confirmed":false,"track_ids_provisional":true,
        "player_frame_scope_ball_job_id":job,
        "player_frame_scope_sha256":format!("{:x}",Sha256::digest(&evidence))
    })).unwrap();
    let saved =
        load_project_replay(project.clone(), "abc123def456", "match.mp4", &id, &cancel).unwrap();
    assert_eq!(saved.motion.points, motion.points);
    assert_eq!(saved.motion.interpolated, motion.interpolated);
    assert_eq!(saved.motion.rejected_frames, motion.rejected_frames);
    assert_eq!(saved.trajectory_sha256, checksum);
    assert_eq!(saved.continuity.unwrap().internal_gap_count, 1);
    fs::remove_dir_all(project).unwrap();
}

#[test]
fn upper_frame_flight_remains_synthetic_and_not_a_visible_touch_box() {
    let row = CanonicalBallFrame {
        frame: 0,
        ball: Some([0.45, -0.12]),
        interpolated: true,
        rejected: false,
    };
    assert!(row.validate(0).is_ok());
    assert!(CanonicalBallFrame {
        interpolated: false,
        ..row.clone()
    }
    .validate(0)
    .is_err());
    for ball in [[-0.1, 0.4], [1.1, 0.4], [0.4, 1.1]] {
        assert!(CanonicalBallFrame {
            ball: Some(ball),
            ..row.clone()
        }
        .validate(0)
        .is_err());
    }
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points: vec![row.ball],
        interpolated: vec![true],
        rejected_frames: vec![],
        flight_refined_frames: Vec::new(),
        confidence_frames: 0,
        observed_frames: 0,
    };
    let mut frames = vec![TouchFrame {
        frame_index: 0,
        players: vec![],
        selected_ball: None,
    }];
    use_stabilized_ball(&mut frames, &motion);
    assert!(frames[0].selected_ball.is_none());
}

#[test]
fn upper_frame_flight_does_not_create_stationary_interval() {
    use volley_core::ball_interpolation::{
        stabilize_ball_motion, BallStabilizerSettings, ScoredBallSample,
    };
    let samples = (0..=48)
        .filter_map(|frame| {
            let t = frame as f64 - 24.0;
            let y = 0.00065 * t * t - 0.12;
            (y >= 0.0).then_some(ScoredBallSample {
                frame,
                point: [0.46 - 0.001 * frame as f64, y],
                confidence: 0.9,
            })
        })
        .collect::<Vec<_>>();
    let motion = stabilize_ball_motion(
        &samples,
        49,
        BallStabilizerSettings {
            max_gap_frames: 27,
            ..Default::default()
        },
    )
    .unwrap();
    let intervals =
        crate::cpu_retrack::ball_track::analyze_moving_ball(&motion.points, 1.5, 4.0, 1000)
            .unwrap();
    assert!(intervals.stationary.is_empty());
    assert_eq!(intervals.detected, vec![(1, 47)]);
}

#[test]
fn primary_trajectory_reuse_checks_both_hashes_and_aligns_the_replay_tail() {
    let project = std::env::temp_dir().join(format!("volley-primary-ball-{}", Uuid::new_v4()));
    let job = Uuid::new_v4().simple().to_string();
    let folder = project.join("native_gpu_runs").join(&job);
    fs::create_dir_all(&folder).unwrap();
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points: vec![Some([0.2, 0.5]), Some([0.3, 0.5]), Some([0.4, 0.5])],
        interpolated: vec![false, true, false],
        rejected_frames: vec![],
        flight_refined_frames: Vec::new(),
        confidence_frames: 2,
        observed_frames: 2,
    };
    let checksum = write_ball_trajectory(&folder, &motion, &AtomicBool::new(false)).unwrap();
    let evidence = serde_json::to_vec(&json!({
        "ball_job_id": job,
        "mask": {
            "source_frame_count": 3,
            "ball_stabilizer": {
                "algorithm": "ball_stabilizer_v30",
                "settings": volley_core::ball_interpolation::BallStabilizerSettings::default(),
                "trajectory_sha256": checksum,
                "confidence_frames": 2,
                "observed_frames": 2,
            }
        },
    }))
    .unwrap();
    fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
    let mut replay = json!({
        "player_frame_scope_ball_job_id": job,
        "player_frame_scope_sha256": format!("{:x}", Sha256::digest(&evidence)),
    });
    let (reused, _, version) = load_primary_ball_trajectory(&project, &replay, 2).unwrap();
    assert_eq!(version, "ball_stabilizer_v30");
    assert_eq!(reused.points, motion.points[..2]);
    assert_eq!(reused.interpolated, [false, true]);
    assert_eq!(reused.observed_frames, 1);
    let touch_path = folder.join("touch_detector.json");
    let touch_artifact = serde_json::to_vec(&json!({
        "trajectory_detector_version":"piecewise_ballistic_motion_v25",
        "source_trajectory_sha256":checksum,
        "width":1920,"height":1080,"frames":3,"breaks":[]
    }))
    .unwrap();
    fs::write(&touch_path, &touch_artifact).unwrap();
    let mut touch_mask: Value = serde_json::from_slice(&evidence).unwrap();
    touch_mask["mask"]["trajectory_detector_version"] = json!("piecewise_ballistic_motion_v25");
    touch_mask["mask"]["touch_detector_sha256"] =
        json!(format!("{:x}", Sha256::digest(&touch_artifact)));
    let mut touch_replay = replay.clone();
    let touch_mask_bytes = serde_json::to_vec(&touch_mask).unwrap();
    fs::write(folder.join("rally_mask.json"), &touch_mask_bytes).unwrap();
    touch_replay["player_frame_scope_sha256"] =
        json!(format!("{:x}", Sha256::digest(&touch_mask_bytes)));
    assert!(
        read_primary_touch_breaks(&project, &touch_replay, 1920, 1080, 2)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read(&touch_path).unwrap(), touch_artifact);
    touch_mask["mask"]["trajectory_detector_version"] = json!("piecewise_ballistic_motion_v24");
    let wrong_version = serde_json::to_vec(&touch_mask).unwrap();
    fs::write(folder.join("rally_mask.json"), &wrong_version).unwrap();
    touch_replay["player_frame_scope_sha256"] =
        json!(format!("{:x}", Sha256::digest(&wrong_version)));
    assert!(read_primary_touch_breaks(&project, &touch_replay, 1920, 1080, 2).is_err());
    fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
    fs::write(folder.join(BALL_TRAJECTORY_FILE), b"invalid").unwrap();
    assert!(load_primary_ball_trajectory(&project, &replay, 2).is_err());
    replay["player_frame_scope_sha256"] = json!("invalid");
    assert_eq!(
        load_primary_ball_trajectory(&project, &replay, 2).unwrap_err(),
        "Primary rally mask changed before Ball Stabilizer reuse"
    );
    fs::remove_dir_all(project).unwrap();
}

#[test]
fn incomplete_old_primary_ball_evidence_is_rejected_without_recomputation() {
    let project = std::env::temp_dir().join(format!("volley-old-primary-ball-{}", Uuid::new_v4()));
    let job = Uuid::new_v4().simple().to_string();
    let folder = project.join("native_gpu_runs").join(&job);
    fs::create_dir_all(&folder).unwrap();
    for algorithm in [
        "ball_stabilizer_v18",
        "ball_stabilizer_v19",
        "ball_stabilizer_v20",
        "ball_stabilizer_v21",
        "ball_stabilizer_v22",
        "ball_stabilizer_v23",
        "ball_stabilizer_v24",
        "ball_stabilizer_v25",
        "ball_stabilizer_v26",
    ] {
        let evidence = serde_json::to_vec(&json!({
            "ball_job_id":job,
            "mask":{
                "ball_stabilizer":{"algorithm":algorithm},
                "touch_detector_sha256":"a".repeat(64)
            }
        }))
        .unwrap();
        fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
        let replay = json!({
            "player_frame_scope_ball_job_id":job,
            "player_frame_scope_sha256":format!("{:x}", Sha256::digest(&evidence))
        });
        assert!(
            load_primary_ball_trajectory(&project, &replay, 30).is_err(),
            "{algorithm}"
        );
        assert!(read_primary_touch_breaks(&project, &replay, 1920, 1080, 30).is_err());
    }
    fs::remove_dir_all(project).unwrap();
}

#[test]
fn primary_trajectory_accepts_large_verified_rally_mask() {
    let project =
        std::env::temp_dir().join(format!("volley-large-primary-ball-{}", Uuid::new_v4()));
    let job = Uuid::new_v4().simple().to_string();
    let folder = project.join("native_gpu_runs").join(&job);
    fs::create_dir_all(&folder).unwrap();
    let frames = 6000;
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points: vec![Some([0.2, 0.5]); frames],
        interpolated: vec![false; frames],
        rejected_frames: vec![],
        flight_refined_frames: Vec::new(),
        confidence_frames: frames,
        observed_frames: frames,
    };
    let checksum = write_ball_trajectory(&folder, &motion, &AtomicBool::new(false)).unwrap();
    let intervals: Vec<[usize; 2]> = (0..2000).map(|index| [index * 3, index * 3 + 1]).collect();
    let evidence = serde_json::to_vec(&json!({
        "ball_job_id": job,
        "mask": {
            "source_frame_count": frames,
            "detected": intervals,
            "ball_stabilizer": {
                "algorithm": volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
                "settings": volley_core::ball_interpolation::BallStabilizerSettings::default(),
                "trajectory_sha256": checksum,
                "confidence_frames": frames,
                "observed_frames": frames,
            }
        },
    }))
    .unwrap();
    assert!(evidence.len() as u64 > MAX_MANIFEST_BYTES);
    fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
    let replay = json!({
        "player_frame_scope_ball_job_id": job,
        "player_frame_scope_sha256": format!("{:x}", Sha256::digest(&evidence)),
    });
    let (reused, _, _) = load_primary_ball_trajectory(&project, &replay, frames as u64).unwrap();
    assert_eq!(reused.points, motion.points);
    fs::remove_dir_all(project).unwrap();
}
#[test]
fn stabilized_cpu_replay_filters_false_ball_interpolates_gap_and_preserves_sha() {
    let root = std::env::temp_dir().join(format!("volley-stabilizer-cpu-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("tracked_frames.jsonl");
    let mut bytes = Vec::new();
    let mut block = Vec::new();
    for index in 0..63_u64 {
        let x = if index == 20 || (42..=49).contains(&index) {
            0.92
        } else {
            0.2 + index as f64 * 0.003
        };
        let score = if index == 6 { 0.49 } else { 0.93 };
        let ball = if (31..=33).contains(&index) {
            None
        } else {
            Some(json!({"source_model":"vballnet","detection":{
                "frame_index":index,"class_name":"ball","score":score,
                "bbox_xyxy_norm":[x-0.005,0.4,x+0.005,0.41]
            }}))
        };
        let row = json!({"frame_index":index,"tracked_players":[],
            "selected_ball":ball,"track_ids_provisional":true,
            "confirmed_athlete_identities":false,"touches_confirmed":false});
        bytes.extend(serde_json::to_vec(&row).unwrap());
        bytes.push(b'\n');
        block.push(TouchFrame {
            frame_index: index,
            players: Vec::new(),
            selected_ball: ball.map(|v| TouchBall {
                source_model: "vballnet".into(),
                score: v["detection"]["score"].as_f64().unwrap(),
                bbox_xyxy_norm: serde_json::from_value(v["detection"]["bbox_xyxy_norm"].clone())
                    .unwrap(),
            }),
        });
    }
    fs::write(&path, &bytes).unwrap();
    let samples = block
        .iter()
        .filter_map(|row| {
            let ball = row.selected_ball.as_ref()?;
            let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
            Some(volley_core::ball_interpolation::ScoredBallSample {
                frame: row.frame_index as usize,
                point: [(x1 + x2) * 0.5, (y1 + y2) * 0.5],
                confidence: ball.score as f32,
            })
        })
        .collect::<Vec<_>>();
    let source_folder = root.join("native_gpu_runs").join("a".repeat(32));
    fs::create_dir_all(&source_folder).unwrap();
    let original_motion =
        volley_core::ball_interpolation::stabilize_ball_motion(&samples, 63, Default::default())
            .unwrap();
    let trajectory_sha =
        write_ball_trajectory(&source_folder, &original_motion, &AtomicBool::new(false)).unwrap();
    let evidence = serde_json::to_vec(&json!({
        "ball_job_id":"a".repeat(32),
        "mask":{"source_frame_count":63,"ball_stabilizer":{
            "algorithm":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "settings":volley_core::ball_interpolation::BallStabilizerSettings::default(),
            "trajectory_sha256":trajectory_sha,"confidence_frames":original_motion.confidence_frames,
            "observed_frames":original_motion.observed_frames
        }}
    })).unwrap();
    fs::write(source_folder.join("rally_mask.json"), &evidence).unwrap();
    let replay = json!({"player_frame_scope_ball_job_id":"a".repeat(32),
        "player_frame_scope_sha256":format!("{:x}",Sha256::digest(&evidence))});
    let (motion, _, _) = load_primary_ball_trajectory(&root, &replay, 63).unwrap();
    for (loaded, saved) in motion.points.iter().zip(&original_motion.points) {
        match (loaded, saved) {
            (Some(a), Some(b)) => assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 1e-12),
            (None, None) => {}
            _ => panic!("Canonical trajectory coverage changed"),
        }
    }
    assert_eq!(motion.interpolated, original_motion.interpolated);
    assert_eq!(motion.rejected_frames, original_motion.rejected_frames);
    assert!(motion.rejected_frames.contains(&20));
    assert!(motion.interpolated[20]);
    for frame in 42..=49 {
        assert!(motion.rejected_frames.contains(&frame));
        assert!(motion.interpolated[frame]);
    }
    for i in 31..=33 {
        assert!(motion.interpolated[i]);
    }
    assert!(motion.points[6].is_some());
    assert!(!motion.interpolated[6]);
    let original = block.clone();
    let mut canonical = motion.clone();
    canonical.points[6] = Some([0.15, 0.25]);
    use_stabilized_ball(&mut block, &canonical);
    let accepted = block[6].selected_ball.as_ref().unwrap();
    let center_x = (accepted.bbox_xyxy_norm[0] + accepted.bbox_xyxy_norm[2]) * 0.5;
    assert!((center_x - 0.15).abs() < 1e-9);
    assert_eq!(
        accepted.source_model,
        volley_core::touch_pipeline::STABILIZED_BALL_SOURCE
    );
    assert!(accepted.passes_ball_score(0.67));
    assert_eq!(
        block[20].selected_ball.as_ref().unwrap().source_model,
        volley_core::touch_pipeline::STABILIZED_BALL_SOURCE
    );
    assert_eq!(
        block[32].selected_ball.as_ref().unwrap().source_model,
        volley_core::touch_pipeline::STABILIZED_BALL_SOURCE
    );
    assert_eq!(block[6].selected_ball.as_ref().unwrap().score, 0.49);
    assert!((original[20].selected_ball.as_ref().unwrap().bbox_xyxy_norm[0] - 0.915).abs() < 1e-9);
    assert!(block[20].selected_ball.as_ref().unwrap().bbox_xyxy_norm[0] < 0.4);
    assert!(block[32].selected_ball.is_some());
    assert!(original[32].selected_ball.is_none());
    let mut reflagged = canonical.clone();
    reflagged.interpolated.fill(false);
    let mut same_points = original.clone();
    use_stabilized_ball(&mut same_points, &reflagged);
    assert_eq!(
        serde_json::to_value(&same_points).unwrap(),
        serde_json::to_value(&block).unwrap()
    );
    assert_eq!(
        original[24].selected_ball.as_ref().unwrap().score,
        block[24].selected_ball.as_ref().unwrap().score
    );
    let still_raw = fs::read(&path).unwrap();
    assert_eq!(
        still_raw, bytes,
        "ball stabilizer must not mutate the replay"
    );
    let mut changed = fs::read(source_folder.join(BALL_TRAJECTORY_FILE)).unwrap();
    changed[25] = if changed[25] == b'a' { b'b' } else { b'a' };
    fs::write(source_folder.join(BALL_TRAJECTORY_FILE), changed).unwrap();
    assert!(load_primary_ball_trajectory(&root, &replay, 63).is_err());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn canonical_trajectory_is_immutable_sha_verified_and_source_bound() {
    let root = std::env::temp_dir().join(format!("volley-canonical-ball-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let samples = (0..32usize)
        .filter(|&i| i != 11 && i != 12)
        .map(|i| volley_core::ball_interpolation::ScoredBallSample {
            frame: i,
            point: [0.3 + i as f64 * 0.002, 0.4],
            confidence: 0.95,
        })
        .collect::<Vec<_>>();
    let settings = volley_core::ball_interpolation::BallStabilizerSettings::default();
    let motion =
        volley_core::ball_interpolation::stabilize_ball_motion(&samples, 32, settings).unwrap();
    assert!(motion.interpolated[11]);
    let cancel = AtomicBool::new(false);
    let replay_sha = "a".repeat(64);
    let (id, digest) = persist_stabilized_replay(
        &root,
        ("abc123def456", "match.mp4", &"d".repeat(32)),
        &replay_sha,
        "ball_stabilizer_v30",
        settings,
        &motion,
        &cancel,
    )
    .unwrap();
    let summary = json!({
         "schema":"volley-ball-stabilizer/1","version":"ball_stabilizer_v30",
        "source_replay_id":"d".repeat(32),"source_replay_sha256":replay_sha,
        "artifact_id":id,"trajectory_file":BALL_TRAJECTORY_FILE,
        "trajectory_sha256":digest,"frames":32,"settings":settings,
        "confidence_frames":motion.confidence_frames,"observed_frames":motion.observed_frames,
        "rejected_frames":motion.rejected_frames.len(),
        "interpolated_frames":motion.interpolated.iter().filter(|&&v|v).count()
    });
    let (path, sha) = verified_ball_trajectory(
        &root,
        &summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .unwrap();
    let restored = read_canonical_ball_motion(
        &path,
        &sha,
        32,
        motion.confidence_frames,
        motion.observed_frames,
    )
    .unwrap();
    assert_eq!(restored.points, motion.points);
    assert_eq!(restored.interpolated, motion.interpolated);
    let manifest_path = root
        .join("native_cpu_ball_stabilizer")
        .join(&id)
        .join("manifest.json");
    let published_manifest: Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let mut previous_manifest = published_manifest.clone();
    previous_manifest
        .as_object_mut()
        .unwrap()
        .remove("algorithm_version");
    storage::write_json_atomic(&manifest_path, &previous_manifest).unwrap();
    let mut previous_summary = summary.clone();
    previous_summary["version"] = json!("ball_stabilizer_v1");
    assert!(verified_ball_trajectory(
        &root,
        &previous_summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_ok());
    assert!(verified_ball_trajectory(
        &root,
        &summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_err());
    storage::write_json_atomic(&manifest_path, &published_manifest).unwrap();
    let mut v2_manifest = published_manifest.clone();
    v2_manifest["algorithm_version"] = json!("ball_stabilizer_v2");
    storage::write_json_atomic(&manifest_path, &v2_manifest).unwrap();
    let mut v2_summary = summary.clone();
    v2_summary["version"] = json!("ball_stabilizer_v2");
    assert!(verified_ball_trajectory(
        &root,
        &v2_summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_ok());
    assert!(verified_ball_trajectory(
        &root,
        &summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_err());
    storage::write_json_atomic(&manifest_path, &published_manifest).unwrap();
    let mut v3_manifest = published_manifest.clone();
    v3_manifest["algorithm_version"] = json!("ball_stabilizer_v3");
    storage::write_json_atomic(&manifest_path, &v3_manifest).unwrap();
    let mut v3_summary = summary.clone();
    v3_summary["version"] = json!("ball_stabilizer_v3");
    assert!(verified_ball_trajectory(
        &root,
        &v3_summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_ok());
    assert!(verified_ball_trajectory(
        &root,
        &summary,
        "abc123def456",
        "match.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_err());
    for version in ["ball_stabilizer_v4", "ball_stabilizer_v5"] {
        let mut older_manifest = published_manifest.clone();
        older_manifest["algorithm_version"] = json!(version);
        storage::write_json_atomic(&manifest_path, &older_manifest).unwrap();
        let mut older_summary = summary.clone();
        older_summary["version"] = json!(version);
        assert!(verified_ball_trajectory(
            &root,
            &older_summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_ok());
    }
    storage::write_json_atomic(&manifest_path, &published_manifest).unwrap();
    assert!(verified_ball_trajectory(
        &root,
        &summary,
        "abc123def456",
        "other.mp4",
        &"d".repeat(32),
        &replay_sha,
        32,
    )
    .is_err());
    let original = fs::read(&path).unwrap();
    let mut tampered = original.clone();
    tampered[2] = if tampered[2] == b'a' { b'b' } else { b'a' };
    fs::write(&path, tampered).unwrap();
    assert!(read_canonical_ball_motion(
        &path,
        &sha,
        32,
        motion.confidence_frames,
        motion.observed_frames,
    )
    .is_err());
    fs::remove_dir_all(root).unwrap();
}
