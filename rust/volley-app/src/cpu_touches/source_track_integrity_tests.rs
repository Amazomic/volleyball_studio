use super::*;

#[test]
fn near_hand_overrides_other_players_foot_in_pending_selection() {
    let contact = |joint, distance, normalized_distance| volley_core::pose_contact::BodyContact {
        joint_indices: [joint, joint],
        point_px: [320.0 + distance, 144.0],
        distance_px: distance,
        normalized_distance,
    };
    let event = |id, probability, landmark| PhysicalTouchCandidate {
        frame_index: 1086,
        provisional_track_id: Some(id),
        probability,
        ball_x_px: 320.0,
        ball_y_px: 144.0,
        motion_frame_index: 1086,
        direction_change_deg: 90.0,
        speed_before_px_frame: 10.0,
        speed_after_px_frame: 13.0,
        velocity_residual_px_frame: 25.0,
        technique: "unknown_touch",
        action_prediction: None,
        court: None,
        physical_motion_supported: true,
        body_contact_supported: true,
        contact_landmark: Some(landmark),
        contact_pose_sample_frame: None,
        ball_occluded_at_contact: false,
        inferred_body_reach_supported: false,
        athlete_identity_verified: false,
    };
    let foot = event(17, 0.90, contact(15, 1.0, 0.0));
    let hand = event(42, 0.65, contact(9, 9.0, 0.02));
    let mut pending = None;
    assert!(select_pending_touch(&mut pending, foot, 3).is_none());
    assert!(select_pending_touch(&mut pending, hand, 3).is_none());
    assert_eq!(pending.unwrap().provisional_track_id, Some(42));
}

fn occluded_launch(frame: u64) -> PhysicalTouchCandidate {
    PhysicalTouchCandidate {
        frame_index: frame,
        provisional_track_id: Some(12),
        probability: 0.82,
        ball_x_px: 637.5,
        ball_y_px: 377.5,
        motion_frame_index: frame,
        direction_change_deg: 0.0,
        speed_before_px_frame: 0.7,
        speed_after_px_frame: 19.2,
        velocity_residual_px_frame: 19.6,
        technique: "unknown_touch",
        action_prediction: None,
        court: None,
        physical_motion_supported: true,
        body_contact_supported: false,
        contact_landmark: None,
        contact_pose_sample_frame: None,
        ball_occluded_at_contact: true,
        inferred_body_reach_supported: true,
        athlete_identity_verified: false,
    }
}

#[test]
fn td003_type_without_motion_evidence_is_unknown_without_losing_touch() {
    use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
    let mut event = occluded_launch(20);
    event.action_prediction = Some(ActionPrediction {
        kind: ActionKind::Attack,
        method: PredictionMethod::PoseKeypointsV1,
        evidence_score: 0.8,
        depth_ratio: 0.1,
        posture_ratio: 0.4,
    });
    let frames = vec![TouchFrame {
        frame_index: 20,
        players: vec![TouchPlayer {
            track_id: 12,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.2, 0.2, 0.5, 0.8],
        }],
        selected_ball: None,
    }];
    let original = event.clone();
    finalize_contact_type(
        &mut event,
        &frames,
        &[],
        (1920, 1080),
        TouchSettings::default(),
    );
    assert!(event.action_prediction.is_none());
    assert_eq!(event.provisional_track_id, original.provisional_track_id);
    assert_eq!(event.frame_index, original.frame_index);
    assert_eq!(
        event.physical_motion_supported,
        original.physical_motion_supported
    );
    assert_eq!(
        event.inferred_body_reach_supported,
        original.inferred_body_reach_supported
    );
}
#[test]
fn occluded_rebound_with_unique_forearm_motion_is_dig() {
    let root = std::env::temp_dir().join(format!("volley-touch-pose-{}", uuid::Uuid::new_v4()));
    let mut event = occluded_launch(10);
    event.provisional_track_id = None;
    event.inferred_body_reach_supported = false;
    event.ball_x_px = 0.517 * 1920.0;
    event.ball_y_px = 0.458 * 1080.0;
    event.direction_change_deg = 160.0;
    event.speed_before_px_frame = 15.0;
    event.speed_after_px_frame = 30.0;
    event.velocity_residual_px_frame = 45.0;
    let player = TouchPlayer {
        track_id: 2,
        score: 0.9,
        touch_probability: None,
        bbox_xyxy_norm: [0.51, 0.415, 0.57, 0.585],
    };
    let pose = |frame: u64| {
        let t = (frame as f64 - 6.0) / 8.0;
        let mut k = [[0.0; 3]; 17];
        let points = [
            (0, [0.54, 0.45], [0.55, 0.42]),
            (5, [0.55, 0.48], [0.56, 0.44]),
            (6, [0.54, 0.47], [0.55, 0.43]),
            (7, [0.537, 0.50], [0.546, 0.435]),
            (8, [0.530, 0.49], [0.539, 0.425]),
            (9, [0.524, 0.52], [0.532, 0.43]),
            (10, [0.520, 0.51], [0.528, 0.42]),
            (11, [0.55, 0.52], [0.55, 0.49]),
            (12, [0.54, 0.51], [0.54, 0.49]),
        ];
        for (joint, a, b) in points {
            k[joint] = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, 0.9];
        }
        if frame == 10 {
            k[7] = [0.538, 0.458, 0.9];
            k[8] = [0.533, 0.455, 0.9];
            k[9] = [0.525, 0.458, 0.9];
            k[10] = [0.521, 0.460, 0.9];
        }
        PosePlayer {
            track_id: 2,
            keypoints: k,
            interpolated: false,
        }
    };
    let mut frames = (6..=14)
        .map(|frame_index| {
            let point = match frame_index {
                6 => Some([0.49, 0.37]),
                7 => Some([0.50, 0.40]),
                8 => Some([0.51, 0.42]),
                11 => Some([0.52, 0.415]),
                12 => Some([0.518, 0.38]),
                13 => Some([0.517, 0.35]),
                14 => Some([0.516, 0.32]),
                _ => None,
            };
            TouchFrame {
                frame_index,
                players: vec![player.clone()],
                selected_ball: point.map(|[x, y]| TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [x - 0.008, y - 0.014, x + 0.008, y + 0.014],
                }),
            }
        })
        .collect::<Vec<_>>();
    let mut refined = (6..=14)
        .map(|f| (f, vec![pose(f)]))
        .collect::<BTreeMap<_, _>>();
    let run = |frames: &[TouchFrame], refined: &BTreeMap<u64, Vec<PosePlayer>>| {
        let mut events = vec![event.clone()];
        refine_pose_events_policy(
            &mut events,
            frames,
            (1920, 1080),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            refined,
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        events.remove(0)
    };
    let attributed = run(&frames, &refined);
    assert_eq!(attributed.frame_index, 10);
    assert_eq!(attributed.provisional_track_id, Some(2));
    assert_eq!(
        attributed.action_prediction.unwrap().kind,
        volley_core::action_prediction::ActionKind::Dig
    );
    assert!(attributed.body_contact_supported);
    assert!(attributed.ball_occluded_at_contact);
    for f in &mut frames {
        let mut other = player.clone();
        other.track_id = 3;
        f.players.push(other);
        let mut other_pose = pose(f.frame_index);
        other_pose.track_id = 3;
        refined.get_mut(&f.frame_index).unwrap().push(other_pose);
    }
    assert_eq!(run(&frames, &refined).provisional_track_id, None);
    for f in &mut frames {
        if f.frame_index > 10 {
            f.selected_ball = None;
        }
        f.players.retain(|p| p.track_id == 2);
        refined
            .get_mut(&f.frame_index)
            .unwrap()
            .retain(|p| p.track_id == 2);
    }
    assert_eq!(run(&frames, &refined).provisional_track_id, None);
}

#[test]
fn overlapping_passive_player_must_not_steal_one_arm_attack() {
    let root = std::env::temp_dir().join(format!("volley-active-{}", uuid::Uuid::new_v4()));
    let mut event = occluded_launch(10);
    event.provisional_track_id = Some(7);
    event.ball_x_px = 500.0;
    event.ball_y_px = 320.0;
    event.motion_frame_index = 10;
    event.ball_occluded_at_contact = false;
    event.direction_change_deg = 130.0;
    event.velocity_residual_px_frame = 45.0;
    let frames = (0u64..=20)
        .map(|frame_index| {
            let t = (frame_index.min(12) as f64) / 12.0;
            let y = 0.32 - frame_index.abs_diff(10) as f64 * 0.015;
            TouchFrame {
                frame_index,
                players: vec![
                    TouchPlayer {
                        track_id: 3,
                        score: 0.9,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.49, 0.40 - 0.05 * t, 0.59, 0.78 - 0.08 * t],
                    },
                    TouchPlayer {
                        track_id: 7,
                        score: 0.9,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.44, 0.20, 0.52, 0.43],
                    },
                ],
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [0.488, y - 0.012, 0.512, y + 0.012],
                }),
            }
        })
        .collect::<Vec<_>>();
    let refined = (0u64..=20)
        .map(|frame| {
            let t = frame.min(12) as f64 / 12.0;
            let mut active = [[0.0; 3]; 17];
            let mut still = [[0.0; 3]; 17];
            for (i, x, y0, y1) in [
                (0, 0.54, 0.46, 0.40),
                (5, 0.51, 0.51, 0.46),
                (6, 0.56, 0.51, 0.46),
                (7, 0.50, 0.49, 0.40),
                (8, 0.57, 0.58, 0.54),
                (9, 0.50, 0.52, 0.36),
                (10, 0.58, 0.62, 0.60),
            ] {
                active[i] = [x, y0 + (y1 - y0) * t, 0.9];
            }
            for (i, x, y) in [
                (0, 0.47, 0.23),
                (5, 0.48, 0.27),
                (6, 0.45, 0.27),
                (7, 0.49, 0.30),
                (8, 0.46, 0.30),
                (9, 0.50, 0.32),
                (10, 0.47, 0.33),
            ] {
                still[i] = [x, y, 0.9];
            }
            (
                frame,
                vec![
                    PosePlayer {
                        track_id: 3,
                        keypoints: active,
                        interpolated: false,
                    },
                    PosePlayer {
                        track_id: 7,
                        keypoints: still,
                        interpolated: false,
                    },
                ],
            )
        })
        .collect::<BTreeMap<_, _>>();
    let run = |frames: &[TouchFrame],
               refined: &BTreeMap<u64, Vec<PosePlayer>>,
               eligible: &BTreeMap<u64, Vec<u64>>| {
        let mut events = vec![event.clone()];
        refine_pose_events_policy(
            &mut events,
            frames,
            (1000, 1000),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            refined,
            eligible,
            None,
        )
        .unwrap();
        events.remove(0)
    };
    let rising_only = run(&frames, &refined, &BTreeMap::new());
    assert_eq!(rising_only.provisional_track_id, Some(3));
    assert!(rising_only.body_contact_supported);
    assert_ne!(
        rising_only.action_prediction.map(|p| p.kind),
        Some(volley_core::action_prediction::ActionKind::Attack)
    );
    let mut refined = refined;
    for (&frame, row) in &mut refined {
        if frame > 12 {
            let active = &mut row[0].keypoints;
            active[9][1] += (frame - 12) as f64 * 0.025;
        }
    }
    let result = run(&frames, &refined, &BTreeMap::new());
    assert_eq!(result.provisional_track_id, Some(3));
    assert_eq!(
        result.action_prediction.unwrap().kind,
        volley_core::action_prediction::ActionKind::Attack
    );
    assert!(result.body_contact_supported);
    assert_eq!(
        run(&frames, &refined, &BTreeMap::from([(10, vec![7])])).provisional_track_id,
        Some(7)
    );
    // A walking bystander is not an active hitter. Preserve the same
    // contact-time overlap while translating their whole skeleton.
    let mut walking_frames = frames.clone();
    let mut walking_poses = refined.clone();
    for row in &mut walking_frames {
        let dx = (row.frame_index as f64 - 10.0) * 0.006;
        let player = row.players.iter_mut().find(|p| p.track_id == 7).unwrap();
        player.bbox_xyxy_norm[0] += dx;
        player.bbox_xyxy_norm[2] += dx;
        let pose = walking_poses
            .get_mut(&row.frame_index)
            .unwrap()
            .iter_mut()
            .find(|p| p.track_id == 7)
            .unwrap();
        for point in &mut pose.keypoints {
            if point[2] > 0.0 {
                point[0] += dx;
            }
        }
    }
    let result = run(&walking_frames, &walking_poses, &BTreeMap::new());
    assert_eq!(
        result.provisional_track_id,
        Some(3),
        "walking passive player stole contact"
    );
    let mut frozen = refined.clone();
    let initial = frozen[&0][0].keypoints;
    for row in frozen.values_mut() {
        row[0].keypoints = initial;
    }
    assert_eq!(
        run(&frames, &frozen, &BTreeMap::new()).provisional_track_id,
        Some(7)
    );
    let mut synthetic = refined.clone();
    for row in synthetic.values_mut() {
        row[0].interpolated = true;
    }
    let synthetic_poses = synthetic
        .into_iter()
        .map(|(frame_index, players)| PoseFrame {
            frame_index,
            players,
        })
        .collect::<Vec<_>>();
    assert!(overlapping_active_contact(
        &event,
        &frames,
        &synthetic_poses,
        7,
        (1000, 1000),
        TouchSettings::default(),
        None
    )
    .is_none());
}
#[test]
fn overlapping_bent_arms_must_not_steal_an_extended_forearm_receive() {
    let root = std::env::temp_dir().join(format!("volley-forearm-{}", uuid::Uuid::new_v4()));
    let mut event = occluded_launch(10);
    event.provisional_track_id = Some(7);
    event.ball_x_px = 500.0;
    event.ball_y_px = 500.0;
    event.ball_occluded_at_contact = false;
    event.direction_change_deg = 160.0;
    event.velocity_residual_px_frame = 45.0;
    let frames = (0u64..=20)
        .map(|frame_index| {
            let y = 0.50 - frame_index.abs_diff(10) as f64 * 0.015;
            TouchFrame {
                frame_index,
                players: vec![
                    TouchPlayer {
                        track_id: 3,
                        score: 0.9,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.35, 0.34, 0.55, 0.62],
                    },
                    TouchPlayer {
                        track_id: 7,
                        score: 0.9,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.48, 0.46, 0.62, 0.76],
                    },
                ],
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [0.488, y - 0.012, 0.512, y + 0.012],
                }),
            }
        })
        .collect::<Vec<_>>();
    let refined = (0u64..=20)
        .map(|frame| {
            let t = (frame as f64 - 10.0) / 10.0;
            let mut active = [[0.0; 3]; 17];
            let mut other = [[0.0; 3]; 17];
            let wrist = [0.482 + t * 0.075, 0.477 - t * 0.025];
            active[5] = [0.40, 0.40, 0.9];
            active[7] = [(0.40 + wrist[0]) * 0.5, (0.40 + wrist[1]) * 0.5, 0.9];
            active[9] = [wrist[0], wrist[1], 0.9];
            for (j, x, y) in [
                (0, 0.40, 0.37),
                (6, 0.37, 0.40),
                (8, 0.38, 0.45),
                (10, 0.39, 0.50),
                (11, 0.40, 0.53),
                (12, 0.37, 0.53),
            ] {
                active[j] = [x, y, 0.9];
            }
            for (j, x, y) in [
                (0, 0.54, 0.47),
                (5, 0.50, 0.503),
                (6, 0.57, 0.51),
                (7, 0.49, 0.55),
                (8, 0.59, 0.56),
                (9, 0.53 + t * 0.065, 0.53 + t * 0.045),
                (10, 0.55 - t * 0.070, 0.54),
                (11, 0.52, 0.63),
                (12, 0.57, 0.63),
            ] {
                other[j] = [x, y, 0.9];
            }
            (
                frame,
                vec![
                    PosePlayer {
                        track_id: 3,
                        keypoints: active,
                        interpolated: false,
                    },
                    PosePlayer {
                        track_id: 7,
                        keypoints: other,
                        interpolated: false,
                    },
                ],
            )
        })
        .collect::<BTreeMap<_, _>>();
    let run = |refined: &BTreeMap<u64, Vec<PosePlayer>>, eligible: &BTreeMap<u64, Vec<u64>>| {
        let mut events = vec![event.clone()];
        refine_pose_events_policy(
            &mut events,
            &frames,
            (1000, 1000),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            refined,
            eligible,
            None,
        )
        .unwrap();
        events.remove(0)
    };
    let result = run(&refined, &BTreeMap::new());
    assert_eq!(result.provisional_track_id, Some(3));
    assert_eq!(
        result.action_prediction.unwrap().kind,
        volley_core::action_prediction::ActionKind::Dig
    );
    assert!(result
        .contact_landmark
        .unwrap()
        .joint_indices
        .iter()
        .all(|&j| j == 7 || j == 9));
    let mut sparse = frames.clone();
    for row in &mut sparse {
        if row.frame_index == 10 {
            row.selected_ball.as_mut().unwrap().score = 0.13;
        } else {
            row.selected_ball = None;
        }
    }
    let mut events = vec![event.clone()];
    refine_pose_events_policy(
        &mut events,
        &sparse,
        (1000, 1000),
        &root,
        "00000000000000000000000000000000",
        TouchSettings::default(),
        None,
        &refined,
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(events[0].provisional_track_id, Some(3));
    assert_eq!(
        events[0].action_prediction.as_ref().unwrap().kind,
        volley_core::action_prediction::ActionKind::Dig
    );
    let frozen = refined
        .iter()
        .map(|(&at, row)| {
            let mut row = row.clone();
            row[0].keypoints = refined[&10][0].keypoints;
            (at, row)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(run(&frozen, &BTreeMap::new()).provisional_track_id, Some(7));
    assert_eq!(
        run(&refined, &BTreeMap::from([(10, vec![7])])).provisional_track_id,
        Some(7)
    );
}

#[test]
fn overlapping_passive_player_must_not_steal_bilateral_set() {
    let root = std::env::temp_dir().join(format!("volley-overlap-{}", uuid::Uuid::new_v4()));
    let mut event = occluded_launch(10);
    event.provisional_track_id = Some(7);
    event.ball_x_px = 500.0;
    event.ball_y_px = 320.0;
    event.motion_frame_index = 10;
    event.ball_occluded_at_contact = false;
    event.inferred_body_reach_supported = false;
    event.direction_change_deg = 125.0;
    event.velocity_residual_px_frame = 45.0;
    let setter = TouchPlayer {
        track_id: 3,
        score: 0.9,
        touch_probability: None,
        bbox_xyxy_norm: [0.44, 0.30, 0.56, 0.70],
    };
    let passive = TouchPlayer {
        track_id: 7,
        score: 0.9,
        touch_probability: None,
        bbox_xyxy_norm: [0.43, 0.20, 0.52, 0.43],
    };
    let frames = (6u64..=14)
        .map(|frame_index| {
            let y = 0.32 - (frame_index.abs_diff(10) as f64) * 0.025;
            TouchFrame {
                frame_index,
                players: vec![setter.clone(), passive.clone()],
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [0.488, y - 0.012, 0.512, y + 0.012],
                }),
            }
        })
        .collect::<Vec<_>>();
    let mut refined = (6..=14)
        .map(|frame: u64| {
            let t = (frame as f64 - 6.0) / 8.0;
            let mut active = [[0.0; 3]; 17];
            let mut still = [[0.0; 3]; 17];
            for (i, x, y0, y1) in [
                (0, 0.50, 0.365, 0.35),
                (5, 0.47, 0.42, 0.405),
                (6, 0.53, 0.42, 0.405),
                (7, 0.48, 0.41, 0.32),
                (8, 0.54, 0.44, 0.33),
                (9, 0.50, 0.39, 0.29),
                (10, 0.525, 0.42, 0.30),
            ] {
                active[i] = [x, y0 + (y1 - y0) * t, 0.9];
            }
            for (i, x, y) in [
                (0, 0.47, 0.23),
                (5, 0.48, 0.27),
                (6, 0.45, 0.27),
                (7, 0.49, 0.30),
                (8, 0.46, 0.30),
                (9, 0.50, 0.32),
                (10, 0.47, 0.33),
            ] {
                still[i] = [x, y, 0.9];
            }
            (
                frame,
                vec![
                    PosePlayer {
                        track_id: 3,
                        keypoints: active,
                        interpolated: false,
                    },
                    PosePlayer {
                        track_id: 7,
                        keypoints: still,
                        interpolated: false,
                    },
                ],
            )
        })
        .collect::<BTreeMap<_, _>>();
    let run = |frames: &[TouchFrame],
               refined: &BTreeMap<u64, Vec<PosePlayer>>,
               eligible: &BTreeMap<u64, Vec<u64>>| {
        let mut events = vec![event.clone()];
        refine_pose_events_policy(
            &mut events,
            frames,
            (1000, 1000),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            refined,
            eligible,
            None,
        )
        .unwrap();
        events.remove(0)
    };
    let result = run(&frames, &refined, &BTreeMap::new());
    assert_eq!(result.provisional_track_id, Some(3));
    assert_eq!(
        result.action_prediction.unwrap().kind,
        volley_core::action_prediction::ActionKind::OverheadPass
    );
    assert!(result.body_contact_supported);
    assert_eq!(
        run(&frames, &refined, &BTreeMap::from([(10, vec![7])])).provisional_track_id,
        Some(7)
    );
    let mut ambiguous_frames = frames.clone();
    let mut ambiguous_poses = refined.clone();
    for row in &mut ambiguous_frames {
        let mut other = setter.clone();
        other.track_id = 8;
        row.players.push(other);
        let poses = ambiguous_poses.get_mut(&row.frame_index).unwrap();
        let mut other_pose = poses[0].clone();
        other_pose.track_id = 8;
        poses.push(other_pose);
    }
    assert_eq!(
        run(&ambiguous_frames, &ambiguous_poses, &BTreeMap::new()).provisional_track_id,
        Some(7)
    );
    let mut unmeasured = refined.clone();
    unmeasured.get_mut(&10).unwrap()[0].interpolated = true;
    let unmeasured_poses = unmeasured
        .into_iter()
        .map(|(frame_index, players)| PoseFrame {
            frame_index,
            players,
        })
        .collect::<Vec<_>>();
    assert!(overlapping_overhead_release(
        &event,
        &frames,
        &unmeasured_poses,
        7,
        (1000, 1000),
        TouchSettings::default(),
        None
    )
    .is_none());
    let frozen = refined[&10][0].keypoints;
    for row in refined.values_mut() {
        row[0].keypoints = frozen;
    }
    assert_eq!(
        run(&frames, &refined, &BTreeMap::new()).provisional_track_id,
        Some(7)
    );
}

#[test]
fn measured_pose_rejects_distant_geometry_assignment() {
    let root = std::env::temp_dir().join(format!("volley-touch-pose-{}", uuid::Uuid::new_v4()));
    let mut event = occluded_launch(10);
    event.provisional_track_id = Some(18);
    event.ball_x_px = 960.0;
    event.ball_y_px = 450.0;
    event.ball_occluded_at_contact = false;
    event.inferred_body_reach_supported = false;
    event.direction_change_deg = 172.0;
    event.velocity_residual_px_frame = 32.0;
    let player = TouchPlayer {
        track_id: 18,
        score: 0.9,
        touch_probability: None,
        bbox_xyxy_norm: [0.50, 0.48, 0.54, 0.67],
    };
    let mut frame = TouchFrame {
        frame_index: 10,
        players: vec![player],
        selected_ball: Some(TouchBall {
            source_model: "vballnet".into(),
            score: 0.9,
            bbox_xyxy_norm: [0.495, 445.0 / 1080.0, 0.505, 455.0 / 1080.0],
        }),
    };
    let points = std::array::from_fn(|i| [0.52, 0.49 + i as f64 * 0.01, 0.95]);
    let mut refined = BTreeMap::from([(
        10,
        vec![PosePlayer {
            track_id: 18,
            keypoints: points,
            interpolated: false,
        }],
    )]);
    let mut events = vec![event.clone()];
    refine_pose_events_policy(
        &mut events,
        std::slice::from_ref(&frame),
        (1920, 1080),
        &root,
        "00000000000000000000000000000000",
        TouchSettings::default(),
        None,
        &refined,
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].physical_motion_supported);
    assert_eq!(events[0].provisional_track_id, None);
    frame.players.push(TouchPlayer {
        track_id: 21,
        score: 0.8,
        touch_probability: None,
        bbox_xyxy_norm: [0.485, 0.40, 0.515, 0.55],
    });
    let mut near = [[0.50, 0.48, 0.95]; 17];
    near[9] = [0.50, 450.0 / 1080.0, 0.95];
    refined.get_mut(&10).unwrap().push(PosePlayer {
        track_id: 21,
        keypoints: near,
        interpolated: false,
    });
    let mut events = vec![event];
    refine_pose_events_policy(
        &mut events,
        &[frame],
        (1920, 1080),
        &root,
        "00000000000000000000000000000000",
        TouchSettings::default(),
        None,
        &refined,
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(events[0].provisional_track_id, Some(21));
    assert!(events[0].body_contact_supported);
}
#[test]
fn pose_refinement_keeps_only_pose_support_or_strong_occluded_impact() {
    let launch = occluded_launch(651);
    let mut weak = occluded_launch(652);
    weak.ball_occluded_at_contact = false;
    let mut supported = occluded_launch(660);
    supported.ball_occluded_at_contact = false;
    supported.inferred_body_reach_supported = false;
    supported.body_contact_supported = true;
    supported.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [9, 9],
        point_px: [637.5, 322.5],
        distance_px: 5.0,
        normalized_distance: 0.04,
    });
    let mut events = vec![launch, weak, supported];
    retain_refined_pose_candidates(&mut events, &[false, false, true]);
    assert_eq!(
        events
            .iter()
            .map(|event| event.frame_index)
            .collect::<Vec<_>>(),
        vec![651, 660]
    );
}

#[test]
fn inferred_impact_with_real_stable_launch_survives_pose_requirement() {
    let launch = occluded_launch(651);
    let mut events = vec![launch.clone()];
    retain_pose_confirmed_events(&mut events);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].frame_index, 651);
    assert!(!events[0].body_contact_supported);
    for change in 0..7 {
        let mut weaker = launch.clone();
        match change {
            0 => weaker.ball_occluded_at_contact = false,
            1 => weaker.inferred_body_reach_supported = false,
            2 => weaker.speed_before_px_frame = 4.0,
            3 => weaker.speed_after_px_frame = 8.0,
            4 => weaker.velocity_residual_px_frame = 5.0,
            5 => weaker.provisional_track_id = None,
            _ => weaker.physical_motion_supported = false,
        }
        let mut results = vec![weaker];
        retain_pose_confirmed_events(&mut results);
        assert!(results.is_empty(), "invalid launch variant {change}");
    }
}

#[test]
fn next_frame_pose_departure_does_not_replace_occluded_launch_time() {
    let launch = occluded_launch(651);
    let mut departure = occluded_launch(654);
    departure.ball_y_px = 322.5;
    departure.ball_occluded_at_contact = false;
    departure.inferred_body_reach_supported = false;
    departure.body_contact_supported = true;
    departure.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [9, 9],
        point_px: [637.5, 322.5],
        distance_px: 5.0,
        normalized_distance: 0.04,
    });
    departure.direction_change_deg = 7.8;
    departure.speed_before_px_frame = 8.5;
    departure.speed_after_px_frame = 31.1;
    departure.velocity_residual_px_frame = 31.3;
    departure.probability = 0.77;
    let mut pending = None;
    assert!(select_pending_touch(&mut pending, launch, 3).is_none());
    assert!(select_pending_touch(&mut pending, departure, 3).is_none());
    assert_eq!(pending.as_ref().unwrap().frame_index, 651);
    let independent = occluded_launch(660);
    assert_eq!(
        select_pending_touch(&mut pending, independent, 3)
            .unwrap()
            .frame_index,
        651
    );
}

#[test]
fn reconstructed_player_does_not_authorize_missing_source_track() {
    let mut original = (100..103)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: Vec::new(),
            selected_ball: None,
        })
        .collect::<Vec<_>>();
    let player = TouchPlayer {
        track_id: 17,
        score: 0.9,
        bbox_xyxy_norm: [0.30, 0.20, 0.40, 0.70],
        touch_probability: None,
    };
    original[0].players.push(player.clone());
    original[2].players.push(player);
    let interpolated = reconstruct_track_gaps(&original);
    assert!(interpolated[1].players.iter().any(|p| p.track_id == 17));
    assert!(source_frame_contains_track(&original, 100, 17));
    assert!(source_frame_contains_track(&original, 102, 17));
    assert!(!source_frame_contains_track(&original, 101, 17));
    assert!(!source_frame_contains_track(&original, 100, 18));
    assert!(!source_frame_contains_track(&original, 99, 17));
    assert!(!source_frame_contains_track(&original, 103, 17));
}

#[test]
fn nearby_synchronous_contact_survives_small_turn_and_changing_player_box() {
    let root = std::env::temp_dir().join(format!("volley-touch-pose-{}", uuid::Uuid::new_v4()));
    let frames = (10..=13)
        .map(|frame_index| {
            let contact = frame_index == 13;
            TouchFrame {
                frame_index,
                players: vec![TouchPlayer {
                    track_id: 12,
                    score: 0.9,
                    touch_probability: None,
                    bbox_xyxy_norm: if contact {
                        [0.45, 0.32, 0.55, 0.61]
                    } else {
                        [0.45, 0.34, 0.55, 0.54]
                    },
                }],
                selected_ball: Some(TouchBall {
                    source_model: "ball_stabilizer".into(),
                    score: 0.9,
                    bbox_xyxy_norm: if contact {
                        [0.48, 0.305, 0.50, 0.325]
                    } else {
                        [0.49, 0.29, 0.51, 0.31]
                    },
                }),
            }
        })
        .collect::<Vec<_>>();
    let distant = [[0.50, 0.43, 0.95]; 17];
    let mut near = distant;
    near[9] = [0.49, 0.35, 0.95];
    let refined = BTreeMap::from([
        (
            10,
            vec![PosePlayer {
                track_id: 12,
                keypoints: distant,
                interpolated: false,
            }],
        ),
        (
            13,
            vec![PosePlayer {
                track_id: 12,
                keypoints: near,
                interpolated: false,
            }],
        ),
    ]);
    for angle in [0.0, 66.86, 100.0] {
        let mut event = occluded_launch(10);
        event.ball_x_px = 500.0;
        event.ball_y_px = 300.0;
        event.ball_occluded_at_contact = false;
        event.inferred_body_reach_supported = false;
        event.direction_change_deg = angle;
        event.velocity_residual_px_frame = 18.06;
        let run = |refined: &BTreeMap<u64, Vec<PosePlayer>>| {
            let mut events = vec![event.clone()];
            refine_pose_events_policy(
                &mut events,
                &frames,
                (1000, 1000),
                &root,
                "00000000000000000000000000000000",
                TouchSettings::default(),
                None,
                refined,
                &BTreeMap::new(),
                None,
            )
            .unwrap();
            events.remove(0)
        };
        let result = run(&refined);
        assert_eq!(result.provisional_track_id, Some(12), "angle={angle}");
        assert!(result.body_contact_supported, "angle={angle}");
        assert_eq!(result.contact_pose_sample_frame, Some(13));
        let mut remote = refined.clone();
        remote.get_mut(&13).unwrap()[0].keypoints = distant;
        let result = run(&remote);
        assert_eq!(result.provisional_track_id, None);
        assert!(!result.body_contact_supported);
    }
}

#[test]
fn td002_attribution_does_not_change_physical_peak_selection() {
    let mut first = occluded_launch(10);
    first.ball_occluded_at_contact = false;
    first.inferred_body_reach_supported = false;
    first.direction_change_deg = 90.0;
    first.probability = 0.8;
    let mut next = first.clone();
    next.frame_index = 11;
    next.motion_frame_index = 11;
    next.probability = 0.9;
    let mut first_resolved = first.clone();
    first_resolved.provisional_track_id = Some(17);
    first_resolved.body_contact_supported = true;
    let mut next_resolved = next.clone();
    next_resolved.provisional_track_id = Some(20);
    let mut pending = None;
    assert!(select_pending_touch_by(&mut pending, (first, first_resolved), 3, |p| &p.0).is_none());
    assert!(select_pending_touch_by(&mut pending, (next, next_resolved), 3, |p| &p.0).is_none());
    let (physical, resolved) = pending.unwrap();
    assert_eq!(physical.frame_index, 11);
    assert_eq!(resolved.frame_index, 11);
    assert_eq!(resolved.provisional_track_id, Some(20));
}

#[test]
fn td002_single_source_track_is_bound_even_without_pose_or_action_type() {
    let mut event = occluded_launch(10);
    event.provisional_track_id = None;
    event.ball_occluded_at_contact = false;
    event.inferred_body_reach_supported = false;
    let frame = TouchFrame {
        frame_index: 10,
        players: vec![TouchPlayer {
            track_id: 17,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.45, 0.2, 0.7, 0.6],
        }],
        selected_ball: Some(TouchBall {
            source_model: "ball_stabilizer".into(),
            score: 0.6,
            bbox_xyxy_norm: [0.63, 0.37, 0.645, 0.385],
        }),
    };
    let resolved = resolve_motion_attribution(
        &event,
        &[frame],
        &[],
        (1000, 1000),
        TouchSettings::default(),
        &[17],
        None,
        None,
    );
    assert_eq!(resolved.provisional_track_id, Some(17));
    assert!(resolved.action_prediction.is_none());
    assert!(!resolved.body_contact_supported);
    assert_eq!(resolved.frame_index, event.frame_index);
}

#[test]
fn td002_net_crossing_resolves_opposite_side_overlap_without_changing_touch() {
    let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]])
        .unwrap()
        .with_net(Some([[0.5, 0.05], [0.5, 0.65]]))
        .unwrap();
    let mut frames = (0..=19)
        .map(|index| {
            let x = 0.32 + index as f64 * 0.006;
            TouchFrame {
                frame_index: index,
                players: vec![
                    TouchPlayer {
                        track_id: 17,
                        score: 0.9,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.32, 0.25, 0.56, 0.75],
                    },
                    TouchPlayer {
                        track_id: 20,
                        score: 0.9,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.40, 0.25, 0.72, 0.75],
                    },
                ],
                selected_ball: Some(TouchBall {
                    source_model: "ball_stabilizer".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [x - 0.005, 0.4, x + 0.005, 0.41],
                }),
            }
        })
        .collect::<Vec<_>>();
    let mut event = occluded_launch(19);
    event.provisional_track_id = Some(20);
    event.ball_occluded_at_contact = false;
    event.inferred_body_reach_supported = false;
    event.ball_x_px = 434.0;
    event.ball_y_px = 405.0;
    let resolve = |event: &PhysicalTouchCandidate, frames: &[TouchFrame], calibration| {
        resolve_motion_attribution(
            event,
            frames,
            &[],
            (1000, 1000),
            TouchSettings::default(),
            &[17, 20],
            calibration,
            None,
        )
    };
    let mut distant = frames.clone();
    for row in &mut distant {
        row.players[0].bbox_xyxy_norm = [0.28, 0.25, 0.49, 0.75];
    }
    assert_eq!(
        resolve(&event, &distant, Some(&court)).provisional_track_id,
        Some(20)
    );
    let mut separated = frames.clone();
    for row in &mut separated {
        row.players[0].bbox_xyxy_norm = [0.39, 0.25, 0.49, 0.75];
        row.players[1].bbox_xyxy_norm = [0.51, 0.25, 0.61, 0.75];
    }
    assert_eq!(
        resolve(&event, &separated, Some(&court)).provisional_track_id,
        Some(20)
    );
    let same = resolve(&event, &frames, Some(&court));
    assert_eq!(same.provisional_track_id, Some(17));
    assert_eq!(same.frame_index, event.frame_index);
    assert_eq!(same.ball_x_px, event.ball_x_px);
    assert_eq!(same.ball_y_px, event.ball_y_px);
    assert_eq!(
        resolve(&event, &frames, None).provisional_track_id,
        Some(20)
    );
    for row in &mut frames {
        let x = 0.32 + row.frame_index as f64 * 0.015;
        row.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [x - 0.005, 0.4, x + 0.005, 0.41];
    }
    event.ball_x_px = 605.0;
    event.provisional_track_id = Some(17);
    assert_eq!(
        resolve(&event, &frames, Some(&court)).provisional_track_id,
        Some(20)
    );
    for row in &mut frames {
        let x = 0.32 + row.frame_index as f64 * (0.18 / 19.0);
        row.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [x - 0.005, 0.4, x + 0.005, 0.41];
    }
    event.ball_x_px = 500.0;
    event.provisional_track_id = Some(20);
    assert_eq!(
        resolve(&event, &frames, Some(&court)).provisional_track_id,
        Some(20)
    );
}
