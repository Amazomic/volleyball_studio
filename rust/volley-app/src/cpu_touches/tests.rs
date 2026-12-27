#[test]
fn server_position_accepts_a_stationary_track_after_serve_and_never_fabricates_a_track() {
    let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
    let mut frames = serve_entry_fixture(100, 8);
    for row in &mut frames {
        row.selected_ball = None;
        for player in &mut row.players {
            let x = if player.track_id == 42 { 0.9 } else { 0.68 };
            player.bbox_xyxy_norm = [x - 0.01, 0.35, x + 0.01, 0.5];
        }
    }
    assert_eq!(
        likely_server_by_position(&frames, 100, &court, 0.3),
        Some(42)
    );
    assert_eq!(likely_server_by_position(&[], 100, &court, 0.3), None);
    for row in &mut frames[8..] {
        let mut other = row.players[1].clone();
        other.track_id = 43;
        other.bbox_xyxy_norm[0] -= (row.frame_index - 108) as f64 * 0.002;
        other.bbox_xyxy_norm[2] -= (row.frame_index - 108) as f64 * 0.002;
        row.players.push(other);
    }
    assert_eq!(likely_server_by_position(&frames, 100, &court, 0.3), None);
}

#[test]
fn overhead_motion_uses_unique_visible_rear_and_rejects_arms_down_front() {
    use super::*;
    let event = PhysicalTouchCandidate {
        frame_index: 50,
        provisional_track_id: Some(4),
        probability: 0.8,
        ball_x_px: 470.0,
        ball_y_px: 380.0,
        motion_frame_index: 50,
        direction_change_deg: 100.0,
        speed_before_px_frame: 8.0,
        speed_after_px_frame: 20.0,
        velocity_residual_px_frame: 23.0,
        technique: "unknown_touch",
        action_prediction: None,
        court: None,
        physical_motion_supported: true,
        body_contact_supported: false,
        contact_landmark: None,
        contact_pose_sample_frame: None,
        ball_occluded_at_contact: false,
        inferred_body_reach_supported: false,
        athlete_identity_verified: false,
    };
    let mut front_pose = PosePlayer {
        track_id: 4,
        keypoints: [[0.0; 3]; 17],
        interpolated: false,
    };
    for (i, y) in [
        (0, 0.47),
        (5, 0.49),
        (6, 0.49),
        (7, 0.51),
        (8, 0.51),
        (9, 0.54),
        (10, 0.54),
    ] {
        front_pose.keypoints[i] = [0.47, y, 0.8];
    }
    let mut rear_pose = PosePlayer {
        track_id: 7,
        keypoints: [[0.0; 3]; 17],
        interpolated: false,
    };
    rear_pose.keypoints[0] = [0.47, 0.42, 0.6];
    rear_pose.keypoints[1] = [0.47, 0.415, 0.6];
    let player = |id, bbox| TouchPlayer {
        track_id: id,
        score: 0.8,
        touch_probability: None,
        bbox_xyxy_norm: bbox,
    };
    let frames = vec![TouchFrame {
        frame_index: 50,
        players: vec![
            player(4, [0.44, 0.45, 0.49, 0.60]),
            player(7, [0.46, 0.41, 0.49, 0.45]),
        ],
        selected_ball: Some(TouchBall {
            source_model: "vballnet".into(),
            score: 0.8,
            bbox_xyxy_norm: [0.47, 0.39, 0.49, 0.41],
        }),
    }];
    let refined = BTreeMap::from([
        (48, vec![rear_pose.clone()]),
        (50, vec![front_pose]),
        (52, vec![rear_pose]),
    ]);
    let rear = OccludedTouchTrack {
        track_id: 7,
        full: [0.45, 0.41, 0.5, 0.52],
        visible: vec![[0.46, 0.41, 0.49, 0.45]],
        fronts: vec![4],
    };
    let occluded = BTreeMap::from([(50, vec![rear.clone()])]);
    let mut events = vec![event.clone()];
    resolve_overhead_occlusion(
        &mut events,
        &frames,
        &refined,
        &occluded,
        (1000, 1000),
        TouchSettings::default(),
        &BTreeMap::new(),
    );
    assert_eq!(events[0].provisional_track_id, Some(7));
    assert!(!events[0].body_contact_supported);
    let mut events = vec![event.clone()];
    resolve_overhead_occlusion(
        &mut events,
        &frames,
        &refined,
        &BTreeMap::new(),
        (1000, 1000),
        TouchSettings::default(),
        &BTreeMap::new(),
    );
    assert_eq!(events[0].provisional_track_id, None);
    let mut other = rear;
    other.track_id = 8;
    let mut ambiguous_frames = frames.clone();
    ambiguous_frames[0]
        .players
        .push(player(8, [0.46, 0.41, 0.49, 0.45]));
    let mut ambiguous_poses = refined.clone();
    for f in [48, 52] {
        let mut p = ambiguous_poses[&f][0].clone();
        p.track_id = 8;
        ambiguous_poses.get_mut(&f).unwrap().push(p);
    }
    let mut ambiguous = occluded;
    ambiguous.get_mut(&50).unwrap().push(other);
    let mut events = vec![event];
    resolve_overhead_occlusion(
        &mut events,
        &ambiguous_frames,
        &ambiguous_poses,
        &ambiguous,
        (1000, 1000),
        TouchSettings::default(),
        &BTreeMap::new(),
    );
    assert_eq!(events[0].provisional_track_id, None);
}
#[test]
fn unassigned_turn_can_use_bracketed_rear_geometry_without_claiming_body_contact() {
    use super::*;
    let event = PhysicalTouchCandidate {
        frame_index: 50,
        provisional_track_id: None,
        probability: 0.8,
        ball_x_px: 425.0,
        ball_y_px: 380.0,
        motion_frame_index: 50,
        direction_change_deg: 160.0,
        speed_before_px_frame: 18.0,
        speed_after_px_frame: 10.0,
        velocity_residual_px_frame: 27.0,
        technique: "unknown_touch",
        action_prediction: None,
        court: None,
        physical_motion_supported: true,
        body_contact_supported: false,
        contact_landmark: None,
        contact_pose_sample_frame: None,
        ball_occluded_at_contact: false,
        inferred_body_reach_supported: false,
        athlete_identity_verified: false,
    };
    let rear = OccludedTouchTrack {
        track_id: 7,
        full: [0.42, 0.42, 0.45, 0.56],
        visible: vec![],
        fronts: vec![4],
    };
    let player = |id, score, bbox| TouchPlayer {
        track_id: id,
        score,
        bbox_xyxy_norm: bbox,
        touch_probability: None,
    };
    let frame = TouchFrame {
        frame_index: 50,
        players: vec![
            player(7, 0.0, rear.full),
            player(4, 0.9, [0.455, 0.41, 0.50, 0.65]),
        ],
        selected_ball: Some(TouchBall {
            source_model: "vballnet".into(),
            score: 0.9,
            bbox_xyxy_norm: [0.415, 0.37, 0.435, 0.39],
        }),
    };
    let mut pose = PosePlayer {
        track_id: 7,
        keypoints: [[0.0; 3]; 17],
        interpolated: false,
    };
    pose.keypoints[0] = [0.435, 0.43, 0.7];
    pose.keypoints[1] = [0.432, 0.429, 0.7];
    let poses = BTreeMap::from([(46, vec![pose.clone()]), (55, vec![pose])]);
    let occluded = BTreeMap::from([(50, vec![rear])]);
    let mut events = vec![event.clone()];
    resolve_nearest_occluded_track(
        &mut events,
        std::slice::from_ref(&frame),
        &poses,
        &occluded,
        (1000, 1000),
        TouchSettings::default(),
        &BTreeMap::new(),
    );
    assert_eq!(events[0].provisional_track_id, Some(7));
    assert!(!events[0].body_contact_supported);
    let mut ambiguous = frame;
    ambiguous
        .players
        .push(player(8, 0.9, [0.42, 0.42, 0.45, 0.56]));
    let mut events = vec![event];
    resolve_nearest_occluded_track(
        &mut events,
        &[ambiguous],
        &poses,
        &occluded,
        (1000, 1000),
        TouchSettings::default(),
        &BTreeMap::new(),
    );
    assert_eq!(events[0].provisional_track_id, None);
}

#[test]
fn overhead_ball_cannot_be_assigned_to_player_with_both_arms_down() {
    let mut pose = super::PosePlayer {
        track_id: 4,
        keypoints: [[0.0; 3]; 17],
        interpolated: false,
    };
    for (i, y) in [
        (0, 0.46),
        (5, 0.48),
        (6, 0.48),
        (7, 0.51),
        (8, 0.51),
        (9, 0.54),
        (10, 0.53),
    ] {
        pose.keypoints[i] = [0.48, y, 0.8];
    }
    assert!(super::overhead_contact_contradicted(
        &pose, 0.38, 0.008, 0.15, 0.28
    ));
    pose.keypoints[10][1] = 0.40;
    assert!(!super::overhead_contact_contradicted(
        &pose, 0.38, 0.008, 0.15, 0.28
    ));
    pose.keypoints[10][1] = 0.53;
    pose.keypoints[10][2] = 0.1;
    assert!(!super::overhead_contact_contradicted(
        &pose, 0.38, 0.008, 0.15, 0.28
    ));
}
#[test]
fn occlusion_visibility_keeps_hidden_tracks_out_of_touch_geometry() {
    let player = |id, score, regions: serde_json::Value| {
        serde_json::json!({
            "track_id":id,"is_verified_athlete":false,
            "detection":{"frame_index":0,"class_name":"player","query_index":0,
                "score":score,"bbox_xyxy_norm":[0.2,0.2,0.4,0.6]},
            "visible_regions":regions
        })
    };
    let source: super::TrackedFrame = serde_json::from_value(serde_json::json!({
        "frame_index":0,"tracked_players":[
            player(7,0.0,serde_json::json!([])),
            player(4,0.8,serde_json::json!([[0.2,0.2,0.4,0.3]]))
        ],"track_ids_provisional":true,
        "confirmed_athlete_identities":false,"touches_confirmed":false
    }))
    .unwrap();
    let frame = super::transform_frame(source, 0).unwrap();
    assert_eq!(frame.players.len(), 1);
    assert_eq!(frame.players[0].track_id, 4);
    assert_eq!(frame.players[0].bbox_xyxy_norm, [0.2, 0.2, 0.4, 0.3]);
}

fn serve_entry_fixture(start: u64, delay: u64) -> Vec<TouchFrame> {
    (start..start + 90)
        .map(|frame_index| {
            let offset = frame_index - start;
            let mut players = vec![TouchPlayer {
                track_id: 7,
                score: 0.9,
                bbox_xyxy_norm: [0.45, 0.43, 0.48, 0.55],
                touch_probability: None,
            }];
            if offset >= delay {
                let movement = ((offset - delay) as f64 * 0.004).min(0.15);
                players.push(TouchPlayer {
                    track_id: 42,
                    score: 0.9,
                    bbox_xyxy_norm: [0.50, 0.94 - movement, 0.54, 1.0 - movement],
                    touch_probability: None,
                });
            }
            TouchFrame {
                frame_index,
                players,
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [0.41, 0.30, 0.43, 0.32],
                }),
            }
        })
        .collect()
}

#[test]
fn serve_roster_regression_visible_launch_without_pose_and_late_interior() {
    let mut frames = serve_entry_fixture(100, 24);
    for frame in &mut frames {
        frame.players[0].bbox_xyxy_norm = [0.40, 0.30, 0.45, 0.50];
    }
    let visible = visible_launch_players(&frames, 100, 0.35, |id| id == 7);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].0, 7);
    for frame in &mut frames[24..] {
        frame.players[1].bbox_xyxy_norm = [0.60, 0.60, 0.65, 0.80];
    }
    assert_eq!(
        unique_post_serve_entry(&frames, 100, 100, |id| id == 42, true),
        Some(42)
    );
    assert_eq!(
        unique_post_serve_entry(&frames, 100, 100, |id| id == 42, false),
        None
    );
}

#[test]
fn serve_roster_regression_clipped_server_at_flight_start() {
    let mut frames = serve_entry_fixture(100, 0);
    for frame in &mut frames {
        frame.players.retain(|p| p.track_id == 42);
        for player in &mut frame.players {
            player.bbox_xyxy_norm = [0.66, 0.80, 0.90, 1.0];
        }
        frame.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [0.73, 0.67, 0.75, 0.69];
    }
    let visible = visible_launch_players(&frames, 104, 0.35, |_| true);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].0, 42);
}

#[test]
fn serve_roster_regression_partially_visible_entry() {
    let frames = serve_entry_fixture(100, 0);
    let proposal = initial_serve_proposal(&frames, 100, TouchSettings::default(), None);
    assert_eq!(proposal.provisional_track_id, Some(42));
}

#[test]
fn offscreen_serve_links_unique_stable_edge_entry() {
    for delay in [24, 50] {
        let frames = serve_entry_fixture(100, delay);
        let proposal = initial_serve_proposal(&frames, 100, TouchSettings::default(), None);
        assert_eq!(proposal.provisional_track_id, Some(42));
        assert!(!proposal.identity_verified);
    }
}

#[test]
fn serve_without_calibration_prefers_a_unique_track_near_the_ball() {
    let mut frames = serve_entry_fixture(100, 50);
    for frame in &mut frames {
        frame.players[0].bbox_xyxy_norm = [0.40, 0.30, 0.45, 0.50];
    }
    assert_eq!(
        initial_serve_proposal(&frames, 100, TouchSettings::default(), None).provisional_track_id,
        Some(7)
    );
}
fn visible_serve_fixture(ids: &[u64], moving: bool) -> (Vec<TouchFrame>, Vec<PoseFrame>) {
    let mut frames = serve_entry_fixture(100, 24);
    for frame in &mut frames {
        frame.players[0].bbox_xyxy_norm = [0.40, 0.25, 0.45, 0.50];
        for &id in ids.iter().filter(|&&id| id != 7) {
            let mut another = frame.players[0].clone();
            another.track_id = id;
            frame.players.push(another);
        }
        if frame.frame_index > 100 {
            let dy = ((frame.frame_index - 100) as f64 * 0.015).min(0.2);
            frame.selected_ball.as_mut().unwrap().bbox_xyxy_norm =
                [0.41, 0.30 - dy, 0.43, 0.32 - dy];
        }
    }
    let poses = [100, 104]
        .into_iter()
        .map(|frame_index| {
            let players = ids
                .iter()
                .map(|&track_id| {
                    let mut keypoints = [[0.0; 3]; 17];
                    keypoints[5] = [0.42, 0.42, 0.9];
                    keypoints[7] = [0.42, 0.36, 0.9];
                    keypoints[9] = [
                        0.42,
                        if moving && frame_index == 104 {
                            0.27
                        } else {
                            0.31
                        },
                        0.9,
                    ];
                    PosePlayer {
                        track_id,
                        keypoints,
                        interpolated: false,
                    }
                })
                .collect();
            PoseFrame {
                frame_index,
                players,
            }
        })
        .collect();
    (frames, poses)
}

#[test]
fn detector_serve_uses_actual_strike_after_padding() {
    let (mut frames, _) = visible_serve_fixture(&[7], true);
    for row in &mut frames {
        row.frame_index += 60;
    }
    let result = detector_serve_proposal(&frames, (100, 160), TouchSettings::default(), None);
    assert_eq!(result.provisional_track_id, Some(7));
}

#[test]
fn opening_serve_classifies_observed_strike_not_opponent_reception() {
    use volley_core::action_prediction::ActionKind;
    let mut frames = serve_entry_fixture(100, 24);
    frames[46].players[0].track_id = 6;
    let mut proposal = InitialServeProposal {
        rally_start_frame: 100,
        trajectory_start_frame: Some(145),
        first_crossing_frame: Some(170),
        projected_from: None,
        provisional_track_id: Some(6),
        kind: "serve",
        identity_verified: false,
        source: "rally_trajectory_start_v1",
    };
    let [mut event, _] = recorded_rebound_and_departure(146);
    event.ball_occluded_at_contact = false;
    event.speed_after_px_frame = 32.0;
    event.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [8, 10],
        point_px: [496.0, 350.0],
        distance_px: 0.25,
        normalized_distance: 0.0,
    });
    event.court = Some(volley_core::court_geometry::CourtContactEvidence {
        x_m: 9.5,
        y_m: 0.0,
        side: CourtSide::Far,
        near_net: false,
        in_serve_zone: true,
    });
    let mut other = event.clone();
    other.provisional_track_id = Some(42);
    classify_opening_serve(&mut other, &proposal, &frames, (1280, 720));
    assert!(other.action_prediction.is_none());
    let mut reception = event.clone();
    reception.frame_index = 180;
    classify_opening_serve(&mut reception, &proposal, &frames, (1280, 720));
    assert!(reception.action_prediction.is_none());
    classify_opening_serve(&mut event, &proposal, &frames, (1280, 720));
    assert_eq!(
        event.action_prediction.as_ref().map(|p| p.kind),
        Some(ActionKind::Serve)
    );
    snap_initial_serve(std::slice::from_mut(&mut proposal), &event);
    assert_eq!(proposal.trajectory_start_frame, Some(146));
    assert!(retain_serve_sequence_event(&mut event, &proposal));
    let mut duplicate = event.clone();
    duplicate.frame_index = 150;
    duplicate.motion_frame_index = 150;
    duplicate.direction_change_deg = 90.0;
    duplicate.probability = 0.99;
    let mut pending = Some(event.clone());
    assert!(select_pending_touch(&mut pending, duplicate, 3).is_none());
    let mut same_track_echo = event.clone();
    same_track_echo.frame_index = 149;
    same_track_echo.action_prediction = None;
    assert!(!retain_serve_sequence_event(
        &mut same_track_echo,
        &proposal
    ));
    assert!(!retain_serve_sequence_event(&mut other, &proposal));
    let mut echo = reception.clone();
    echo.frame_index = 169;
    assert!(!retain_serve_sequence_event(&mut echo, &proposal));
    assert!(retain_serve_sequence_event(&mut reception, &proposal));
    let mut late_serve = event.clone();
    late_serve.frame_index = 180;
    assert!(retain_serve_sequence_event(&mut late_serve, &proposal));
    assert!(late_serve.action_prediction.is_none());
    proposal.provisional_track_id = None;
    assert!(!retain_serve_sequence_event(&mut event, &proposal));
}

#[test]
fn delayed_high_serve_uses_return_after_the_initial_player_window() {
    let project = |[x, y, z]: [f64; 3]| {
        let d = 1.0 + 0.05 * x;
        [
            (0.5 + 0.03 * x + 0.04 * y) / d,
            (0.5 - 0.01 * x - 0.09 * z) / d,
        ]
    };
    let court = CourtTransform::new(
        [
            [-9., -4.5, 0.],
            [9., -4.5, 0.],
            [9., 4.5, 0.],
            [-9., 4.5, 0.],
        ]
        .map(project),
    )
    .unwrap()
    .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
    .unwrap();
    let launch = 45;
    let frames = (0..120)
        .map(|frame_index| {
            let t = (frame_index as f64 - launch as f64) / 30.;
            let [x, y] = project([9. - 10. * t, 0., 2.2 + 9.8 * t - 4.905 * t * t]);
            TouchFrame {
                frame_index,
                players: vec![],
                selected_ball: (frame_index >= launch && t <= 2.4 && y >= 0.).then_some(
                    TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                    },
                ),
            }
        })
        .collect::<Vec<_>>();
    let settings = TouchSettings::default();
    assert_eq!(
        calibrated_serve_origin(&frames[..90], 0, &court, settings.min_ball_score),
        None
    );
    assert_eq!(
        calibrated_serve_origin(&frames, 0, &court, settings.min_ball_score),
        Some((launch, CourtSide::Far))
    );
}

#[test]
fn far_serve_uses_deepest_opening_track_without_pose() {
    let project = |[x, y, z]: [f64; 3]| {
        let d = 1.0 + 0.05 * x;
        [
            (0.5 + 0.03 * x + 0.04 * y) / d,
            (0.5 - 0.01 * x - 0.09 * z) / d,
        ]
    };
    let court = CourtTransform::new(
        [
            [-9., -4.5, 0.],
            [9., -4.5, 0.],
            [9., 4.5, 0.],
            [-9., 4.5, 0.],
        ]
        .map(project),
    )
    .unwrap()
    .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
    .unwrap();
    let mut frames = (0..40)
        .map(|frame_index| {
            let t = frame_index as f64 / 30.;
            let [x, y] = project([9. - 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t]);
            let players = [
                (7, 9., 0., 1.8),
                (8, 4., 1., 1.8),
                (9, -5., -1., 1.8),
                (10, 9., 15., 3.),
            ]
            .into_iter()
            .map(|(track_id, x, y, height)| {
                let [cx, bottom] = project([x, y, 0.]);
                let top = project([x, y, height])[1];
                TouchPlayer {
                    track_id,
                    score: 0.9,
                    bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                    touch_probability: None,
                }
            })
            .collect();
            TouchFrame {
                frame_index,
                players,
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                }),
            }
        })
        .collect::<Vec<_>>();
    let settings = TouchSettings::default();
    assert_eq!(
        calibrated_serve_origin(&frames, 0, &court, settings.min_ball_score),
        Some((0, CourtSide::Far))
    );
    let proposal = initial_serve_proposal(&frames, 0, settings, Some(&court));
    assert_eq!(proposal.provisional_track_id, Some(7));
    assert_eq!(proposal.trajectory_start_frame, Some(0));
    assert!(!proposal.identity_verified);

    frames[0].players[1].bbox_xyxy_norm = frames[0].players[0].bbox_xyxy_norm;
    for frame in &mut frames {
        frame.players[2].bbox_xyxy_norm[1] = 0.01;
    }
    let mut late = frames[0].players[0].clone();
    late.track_id = 11;
    late.bbox_xyxy_norm[1] = 0.01;
    for frame in &mut frames[6..] {
        frame.players.push(late.clone());
    }
    assert_eq!(
        initial_serve_proposal(&frames, 0, settings, Some(&court)).provisional_track_id,
        Some(7)
    );
}

#[test]
fn side_camera_serve_uses_court_depth_not_image_height() {
    for (direction, diagonal) in [(-1.0, 0.0), (1.0, 0.0), (-1.0, 0.02), (1.0, 0.02)] {
        let project = |[x, y, z]: [f64; 3]| {
            let lateral = direction * y;
            let d = 1.0 + 0.035 * lateral + diagonal * x;
            [
                0.5 + direction * 0.035 * x / d,
                (0.5 - 0.025 * lateral - diagonal * 0.5 * x - 0.09 * z) / d,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        let frames = (0..40)
            .map(|frame_index| {
                let t = frame_index as f64 / 30.;
                let [x, y] = project([
                    9. - 12. * t,
                    direction * (-2. + t),
                    2.2 + 5.5 * t - 4.905 * t * t,
                ]);
                let players = [(7, 9.5, -2.), (8, 5., 3.), (9, -9., 3.)]
                    .into_iter()
                    .map(|(track_id, x, y)| {
                        let [cx, bottom] = project([x, direction * y, 0.]);
                        let top = project([x, direction * y, 1.8])[1];
                        TouchPlayer {
                            track_id,
                            score: 0.9,
                            bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                            touch_probability: None,
                        }
                    })
                    .collect();
                TouchFrame {
                    frame_index,
                    players,
                    selected_ball: Some(TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                    }),
                }
            })
            .collect::<Vec<_>>();
        let settings = TouchSettings::default();
        assert!(frames[0].players[1].bbox_xyxy_norm[1] < frames[0].players[0].bbox_xyxy_norm[1]);
        assert_eq!(
            calibrated_serve_origin(&frames, 0, &court, settings.min_ball_score),
            Some((0, CourtSide::Far))
        );
        assert_eq!(
            detector_serve_proposal(&frames, (0, 0), settings, Some(&court)).provisional_track_id,
            Some(7)
        );
        assert_eq!(
            initial_serve_proposal(&frames, 0, settings, Some(&court)).provisional_track_id,
            Some(7)
        );
    }
}

#[test]
fn calibrated_serve_does_not_promote_unverified_arm_motion() {
    let (frames, _) = visible_serve_fixture(&[7], true);
    let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]])
        .unwrap()
        .with_net(Some([[0.5, 0.05], [0.5, 0.65]]))
        .unwrap();
    let result = initial_serve_proposal(&frames, 100, TouchSettings::default(), Some(&court));
    assert_eq!(result.provisional_track_id, None);
    assert_eq!(result.trajectory_start_frame, None);
}

#[test]
fn opening_incoming_trajectory_keeps_server_on_original_side() {
    let project = |[x, y, z]: [f64; 3]| {
        let d = 1.0 + 0.035 * y;
        [0.5 + 0.035 * x / d, (0.5 - 0.025 * y - 0.09 * z) / d]
    };
    let court = CourtTransform::new(
        [
            [-9., -4.5, 0.],
            [9., -4.5, 0.],
            [9., 4.5, 0.],
            [-9., 4.5, 0.],
        ]
        .map(project),
    )
    .unwrap()
    .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
    .unwrap();
    for direction in [-1., 1.] {
        for delay in [0, 16, 95, 160] {
            let frames = (0..210)
                .map(|frame_index| {
                    let t = (frame_index as f64 - 12.) / 30.;
                    let ball = if frame_index < 12 {
                        project([direction * (-4. - 20. * t), 0., 1.8 - 3. * t])
                    } else {
                        project([
                            direction * (-4. + 12. * t),
                            0.,
                            1.8 + 5.5 * t - 4.905 * t * t,
                        ])
                    };
                    let mut players = vec![];
                    for (id, x, y) in [(7, 9.5, 0.), (8, 3., 1.), (9, -4., 0.)] {
                        if id == 7 && frame_index < delay {
                            continue;
                        }
                        let x = if id == 7 && delay > 0 { 7. } else { x };
                        let [cx, bottom] = project([direction * x, y, 0.]);
                        let top = project([direction * x, y, 1.8])[1];
                        players.push(TouchPlayer {
                            track_id: id,
                            score: 0.9,
                            bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                            touch_probability: None,
                        });
                    }
                    TouchFrame {
                        frame_index,
                        players,
                        selected_ball: Some(TouchBall {
                            source_model: "vballnet".into(),
                            score: 0.9,
                            bbox_xyxy_norm: [
                                ball[0] - 0.003,
                                ball[1] - 0.003,
                                ball[0] + 0.003,
                                ball[1] + 0.003,
                            ],
                        }),
                    }
                })
                .collect::<Vec<_>>();
            let proposal =
                initial_serve_proposal(&frames, 0, TouchSettings::default(), Some(&court));
            assert_eq!(
                proposal.provisional_track_id,
                Some(7),
                "direction={direction}, delay={delay}"
            );
            assert_eq!(proposal.trajectory_start_frame, Some(0));
            assert!(proposal
                .first_crossing_frame
                .is_some_and(|frame| frame < 12));
            let [mut reception, _] = recorded_rebound_and_departure(12);
            reception.provisional_track_id = Some(9);
            assert!(retain_serve_sequence_event(&mut reception, &proposal));
        }
    }
}
#[test]
fn quantized_opening_reception_survives_4k_pixel_tolerance() {
    let coords = [
        (202., 107.),
        (203., 112.),
        (203., 115.),
        (205., 119.),
        (203., 128.),
        (207., 132.),
        (210., 142.),
        (203., 152.),
        (208., 148.),
        (209., 149.),
        (211., 149.),
        (214., 139.),
        (218., 131.),
        (224., 128.),
        (227., 119.),
        (230., 112.),
        (233., 104.),
        (237., 97.),
        (240., 92.),
    ];
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points: coords
            .iter()
            .map(|&(x, y)| Some([x / 512., y / 288.]))
            .collect(),
        interpolated: vec![false; coords.len()],
        rejected_frames: vec![],
        flight_refined_frames: vec![],
        confidence_frames: coords.len(),
        observed_frames: coords.len(),
    };
    let impacts = trajectory_breaks(&motion, (2160, 3840), &AtomicBool::new(false)).unwrap();
    let impact = impacts.iter().find(|i| i.frame == 7).unwrap();
    assert_eq!(impact.frame, 7);
    assert!(impact.motion.angle > 150.0);
    assert!((impact.position[1] - 152.0 / 288.0 * 3840.0).abs() < 0.01);
}

#[test]
fn serve_track_must_be_on_ballistic_origin_side() {
    let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
    let mut frames = serve_entry_fixture(100, 24);
    for frame in &mut frames {
        frame.players[0].bbox_xyxy_norm = [0.65, 0.25, 0.75, 0.65];
    }
    assert!(!serve_track_on_origin_side(
        &frames,
        7,
        &court,
        CourtSide::Near
    ));
    assert!(serve_track_on_origin_side(
        &frames,
        7,
        &court,
        CourtSide::Far
    ));
}

#[test]
fn visible_serve_takes_precedence_over_late_entry() {
    let (frames, _) = visible_serve_fixture(&[7], true);
    assert_eq!(
        initial_serve_proposal(&frames, 100, TouchSettings::default(), None).provisional_track_id,
        Some(7)
    );
}

#[test]
fn serve_attribution_accepts_a_stationary_player_near_the_ball() {
    let (frames, _) = visible_serve_fixture(&[7], false);
    assert_eq!(
        initial_serve_proposal(&frames, 100, TouchSettings::default(), None).provisional_track_id,
        Some(7)
    );
}

#[test]
fn ambiguous_visible_contact_blocks_offscreen_fallback() {
    let (frames, _) = visible_serve_fixture(&[7, 8], true);
    assert_eq!(
        initial_serve_proposal(&frames, 100, TouchSettings::default(), None).provisional_track_id,
        None
    );
}

#[test]
fn offscreen_serve_rejects_ambiguous_entries_and_interior_reappearance() {
    let mut frames = serve_entry_fixture(100, 24);
    for frame in &mut frames[24..] {
        let mut another = frame.players[1].clone();
        another.track_id = 43;
        frame.players.push(another);
    }
    assert_eq!(
        initial_serve_proposal(&frames, 100, TouchSettings::default(), None).provisional_track_id,
        None
    );
    let mut frames = serve_entry_fixture(100, 24);
    for frame in &mut frames[24..] {
        frame.players[1].bbox_xyxy_norm = [0.60, 0.60, 0.65, 0.80];
    }
    assert_eq!(
        initial_serve_proposal(&frames, 100, TouchSettings::default(), None).provisional_track_id,
        None
    );
}

#[test]
fn initial_serve_rejects_single_interior_detection_after_launch() {
    let mut frames = (100..200)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: Vec::new(),
            selected_ball: (frame_index < 110).then_some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.9,
                bbox_xyxy_norm: [0.49, 0.49, 0.51, 0.51],
            }),
        })
        .collect::<Vec<_>>();
    frames[60].players.push(TouchPlayer {
        track_id: 42,
        score: 0.9,
        bbox_xyxy_norm: [0.44, 0.3, 0.56, 0.75],
        touch_probability: None,
    });
    let proposal = initial_serve_proposal(&frames, 100, TouchSettings::default(), None);
    assert_eq!(proposal.rally_start_frame, 100);
    assert_eq!(proposal.trajectory_start_frame, Some(100));
    assert_eq!(proposal.provisional_track_id, None);
    assert!(!proposal.identity_verified);
}

#[test]
fn initial_serve_does_not_guess_between_ambiguous_players() {
    let frames = vec![TouchFrame {
        frame_index: 200,
        selected_ball: Some(TouchBall {
            source_model: "vballnet".into(),
            score: 0.9,
            bbox_xyxy_norm: [0.49, 0.49, 0.51, 0.51],
        }),
        players: [7, 8]
            .map(|track_id| TouchPlayer {
                track_id,
                score: 0.9,
                bbox_xyxy_norm: [0.44, 0.3, 0.56, 0.75],
                touch_probability: None,
            })
            .to_vec(),
    }];
    let proposal = initial_serve_proposal(&frames, 200, TouchSettings::default(), None);
    assert_eq!(proposal.provisional_track_id, None);
}
#[test]
fn minimum_contact_confidence_applies_to_all_pose_motion_candidates() {
    let scores = [0.29, 0.48, 0.64, 0.83];
    let enabled = |threshold| {
        scores
            .iter()
            .copied()
            .filter(|score| touch_confidence_passes(*score, threshold))
            .collect::<Vec<_>>()
    };
    assert_eq!(enabled(0.48), vec![0.48, 0.64, 0.83]);
    assert_eq!(enabled(0.80), vec![0.83]);
    assert_eq!(enabled(0.99), Vec::<f64>::new());
    assert!(!touch_confidence_passes(f64::NAN, 0.48));
}

use super::*;
use std::path::PathBuf;

#[test]
fn cancelled_touch_scan_does_not_open_source_or_publish_files() {
    let cancelled = AtomicBool::new(true);
    let missing = std::env::temp_dir().join(format!("no-touch-source-{}", Uuid::new_v4()));
    let output = missing.with_extension("jsonl");
    let result = detect_stream_with_pose(
        &missing,
        &output,
        "no-sha",
        9,
        640,
        360,
        TouchSettings::default(),
        true,
        None,
        None,
        None,
        &[],
        None,
        None,
        None,
        &[],
        None,
        None,
        Some(&cancelled),
    );
    assert_eq!(result.unwrap_err(), "cancelled");
    assert!(!output.exists());
}

fn recorded_rebound_and_departure(frame: u64) -> [PhysicalTouchCandidate; 2] {
    let impact = PhysicalTouchCandidate {
        frame_index: frame,
        provisional_track_id: Some(6),
        probability: 0.73045,
        ball_x_px: 496.25,
        ball_y_px: 350.0,
        motion_frame_index: frame,
        direction_change_deg: 164.05,
        speed_before_px_frame: 15.0,
        speed_after_px_frame: 18.20,
        velocity_residual_px_frame: 32.88,
        technique: "unknown_touch",
        action_prediction: None,
        court: None,
        physical_motion_supported: true,
        body_contact_supported: true,
        contact_landmark: None,
        contact_pose_sample_frame: None,
        ball_occluded_at_contact: true,
        inferred_body_reach_supported: false,
        athlete_identity_verified: false,
    };
    let departure = PhysicalTouchCandidate {
        frame_index: frame + 4,
        provisional_track_id: Some(4),
        probability: 0.62499,
        ball_x_px: 515.0,
        ball_y_px: 282.5,
        motion_frame_index: frame + 4,
        direction_change_deg: 6.71,
        speed_before_px_frame: 7.40,
        speed_after_px_frame: 16.93,
        velocity_residual_px_frame: 14.36,
        body_contact_supported: false,
        ball_occluded_at_contact: false,
        ..impact.clone()
    };
    [impact, departure]
}

#[test]
fn attribution_counts_only_final_known_techniques() {
    use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
    let root = std::env::temp_dir().join(format!("touch-type-count-{}", Uuid::new_v4()));
    let mut writer = BufWriter::new(fs::File::create(&root).unwrap());
    let mut hash = Sha256::new();
    let mut previous = None;
    let [unknown, mut typed] = recorded_rebound_and_departure(235);
    typed.action_prediction = Some(ActionPrediction {
        kind: ActionKind::Attack,
        evidence_score: 0.87,
        method: PredictionMethod::ContactGeometryV1,
        depth_ratio: -0.1,
        posture_ratio: 0.4,
    });
    let mut rejected_block = typed.clone();
    rejected_block.frame_index += 4;
    rejected_block.action_prediction.as_mut().unwrap().kind = ActionKind::Block;
    let classified: Vec<bool> = [unknown, typed, rejected_block]
        .into_iter()
        .map(|event| {
            emit_contextual_touch(
                &mut writer,
                &mut hash,
                event,
                &mut previous,
                &[(0, 300)],
                &[],
                &[],
                None,
                None,
                (640, 360),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(classified, vec![false, true, false]);
    writer.flush().unwrap();
    drop(writer);
    fs::remove_file(root).unwrap();
}

#[test]
fn published_settings_do_not_require_identity_or_pose_for_detection() {
    let default = published_touch_settings(None).unwrap();
    assert!(!default.require_pose);
    assert_eq!(default.algorithm, TouchAlgorithm::BallTrajectory);
    let optional = TouchSettings {
        require_pose: true,
        algorithm: TouchAlgorithm::PoseMotion,
        ..TouchSettings::default()
    };
    let normalized = published_touch_settings(Some(optional)).unwrap();
    assert!(!normalized.require_pose);
    assert_eq!(normalized.algorithm, TouchAlgorithm::BallTrajectory);
}

#[test]
fn regression_0286_unattributed_occluded_motion_before_floor_is_not_player_touch() {
    let [mut attack, mut echo] = recorded_rebound_and_departure(100);
    attack.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [9, 9],
        point_px: [496.25, 350.0],
        distance_px: 0.0,
        normalized_distance: 0.0,
    });
    attack.ball_occluded_at_contact = false;
    echo.frame_index = 111;
    echo.provisional_track_id = None;
    echo.ball_occluded_at_contact = true;
    let mut impact = echo.clone();
    impact.frame_index = 120;
    let mut touches = vec![attack, echo, impact];
    let mut ground = vec![volley_core::motion::GroundContact {
        frame: 120,
        position: [0.4, 0.6],
        landing: "near_half".into(),
    }];
    separate_ground_contacts(&mut touches, &mut ground);
    assert_eq!(
        touches.iter().map(|e| e.frame_index).collect::<Vec<_>>(),
        vec![100]
    );
    assert_eq!(ground.len(), 1);
}

#[test]
fn nearest_player_before_floor_is_not_a_confirmed_touch() {
    let [mut attack, mut nearest] = recorded_rebound_and_departure(100);
    attack.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [9, 9],
        point_px: [496.25, 350.0],
        distance_px: 0.0,
        normalized_distance: 0.0,
    });
    nearest.frame_index = 119;
    nearest.motion_frame_index = 119;
    let mut touches = vec![attack, nearest];
    let mut ground = vec![volley_core::motion::GroundContact {
        frame: 120,
        position: [0.4, 0.6],
        landing: "out".into(),
    }];
    separate_ground_contacts(&mut touches, &mut ground);
    assert_eq!(
        touches.iter().map(|e| e.frame_index).collect::<Vec<_>>(),
        vec![100]
    );
    assert_eq!(ground.len(), 1);
}

#[test]
fn floor_contacts_do_not_remove_body_confirmed_player_contacts() {
    let [mut player, floor] = recorded_rebound_and_departure(235);
    player.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [9, 9],
        point_px: [496.25, 350.0],
        distance_px: 0.0,
        normalized_distance: 0.0,
    });
    let mut echo = floor.clone();
    echo.frame_index += 7;
    let mut touches = vec![player, floor, echo];
    let mut ground = vec![
        volley_core::motion::GroundContact {
            frame: 235,
            position: [0.3, 0.6],
            landing: "line_uncertain".into(),
        },
        volley_core::motion::GroundContact {
            frame: 239,
            position: [0.2, 0.7],
            landing: "out".into(),
        },
    ];
    separate_ground_contacts(&mut touches, &mut ground);
    assert_eq!(touches.len(), 1);
    assert_eq!(touches[0].frame_index, 235);
    assert_eq!(ground.len(), 1);
    assert_eq!(ground[0].frame, 239);
    assert_eq!(ground[0].landing, "out");
}

#[test]
fn only_pose_confirmed_motion_events_are_saved_as_touches() {
    let [mut candidate, geometry_only] = recorded_rebound_and_departure(235);
    let no_landmark = candidate.clone();
    candidate.contact_landmark = Some(volley_core::pose_contact::BodyContact {
        joint_indices: [9, 9],
        point_px: [496.25, 350.0],
        distance_px: 0.0,
        normalized_distance: 0.0,
    });
    let mut touches = vec![geometry_only, no_landmark, candidate];
    retain_pose_confirmed_events(&mut touches);
    assert_eq!(touches.len(), 1);
    assert_eq!(touches[0].technique, "unknown_touch");
    assert!(touches[0].action_prediction.is_none());
    assert!(touches[0].contact_landmark.is_some());
}

#[test]
fn stream_selector_discards_departure_echo_from_different_track() {
    let [impact, departure] = recorded_rebound_and_departure(235);
    let mut pending = Some(impact);
    assert!(select_pending_touch(&mut pending, departure, 3).is_none());
    assert_eq!(pending.unwrap().frame_index, 235);
}

#[test]
fn stream_selector_discards_departure_echo_across_block_boundary() {
    let [impact, departure] = recorded_rebound_and_departure(CHUNK as u64 - 1);
    let mut pending = Some(impact);
    assert!(select_pending_touch(&mut pending, departure, 3).is_none());
    assert_eq!(pending.unwrap().frame_index, CHUNK as u64 - 1);
}

#[test]
fn stream_selector_replaces_approach_echo_with_later_rebound() {
    let [mut impact, mut approach] = recorded_rebound_and_departure(235);
    impact.frame_index = 243;
    impact.motion_frame_index = 243;
    approach.frame_index = 239;
    approach.motion_frame_index = 239;
    let mut pending = Some(approach);
    assert!(select_pending_touch(&mut pending, impact, 3).is_none());
    assert_eq!(pending.unwrap().frame_index, 243);
}

#[test]
fn stream_selector_keeps_independent_body_contact_after_rebound() {
    let [impact, mut second] = recorded_rebound_and_departure(235);
    second.body_contact_supported = true;
    let mut pending = Some(impact);
    let emitted = select_pending_touch(&mut pending, second, 3).unwrap();
    assert_eq!(
        (emitted.frame_index, pending.unwrap().frame_index),
        (235, 239)
    );
}

#[test]
fn stream_selector_keeps_separate_turn_after_rebound() {
    let [impact, mut second] = recorded_rebound_and_departure(235);
    second.direction_change_deg = 80.0;
    let mut pending = Some(impact);
    let emitted = select_pending_touch(&mut pending, second, 3).unwrap();
    assert_eq!(
        (emitted.frame_index, pending.unwrap().frame_index),
        (235, 239)
    );
}

/// Optional read-only quality gate for the 25-second new2 pilot replay.
#[test]
#[ignore = "requires VOLLEY_NEW2_TRACKED_FRAMES pointing at a local 756-frame replay"]
fn new2_physics_priority_does_not_duplicate_7s_or_17s_touches() {
    let input = PathBuf::from(
        std::env::var("VOLLEY_NEW2_TRACKED_FRAMES").expect("pilot replay path required"),
    );
    let manifest: Value =
        serde_json::from_slice(&fs::read(input.parent().unwrap().join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["frames"], 756);
    let sha = manifest["sha256"].as_str().unwrap();
    {
        let output =
            std::env::temp_dir().join(format!("volley-new2-physics-{}.jsonl", Uuid::new_v4()));
        let settings = TouchSettings::default();
        let run = detect_stream(&input, &output, sha, 756, 1280, 720, settings).unwrap();
        let events: Vec<Value> = fs::read_to_string(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        fs::remove_file(&output).unwrap();
        assert_eq!(run.1 as usize, events.len());
        for (start, end) in [(210, 240), (520, 570), (390, 420)] {
            let near: Vec<_> = events
                .iter()
                .filter(|row| (start..end).contains(&row["frame_index"].as_u64().unwrap()))
                .collect();
            assert_eq!(
                near.len(),
                1,
                "pilot: expected one real contact in frames {start}..{end}; actual={near:?}"
            );
        }
    }
}

#[test]
fn unsupported_ball_is_not_touch_evidence() {
    let (bytes, _) = sample_frames(true, 320);
    let first = bytes.split(|byte| *byte == b'\n').next().unwrap();
    let mut raw: Value = serde_json::from_slice(first).unwrap();
    raw["selected_ball"]["source_model"] = json!("unsupported");
    let frame: TrackedFrame = serde_json::from_value(raw).unwrap();
    assert!(transform_frame(frame, 0).is_err());
}
#[test]
fn saved_pose_refines_motion_touch_without_rerunning_gpu() {
    use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
    let root = std::env::temp_dir().join(format!("touch-pose-{}", Uuid::new_v4()));
    let fusion = "a".repeat(32);
    let pose_id = "b".repeat(32);
    let fusion_dir = root.join("native_gpu_fusions").join(&fusion);
    let pose_dir = root.join("native_gpu_pose_runs").join(&pose_id);
    fs::create_dir_all(&fusion_dir).unwrap();
    fs::create_dir_all(&pose_dir).unwrap();
    let source_sha = "e".repeat(64);
    let identity = json!({"bytes":1234,"mtime_ns":4321});
    fs::write(
        fusion_dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "schema":"volley-native-gpu-fusion/1","fusion_id":fusion,
            "project_id":"abc123def456","video":"video.mp4","sha256":source_sha,
            "source_identity":identity,
        }))
        .unwrap(),
    )
    .unwrap();
    let mut points = [[0.5, 0.5, 0.0]; 17];
    points[5] = [0.43, 0.44, 0.95];
    points[6] = [0.57, 0.44, 0.95];
    points[7] = [0.41, 0.31, 0.96];
    points[8] = [0.59, 0.31, 0.96];
    points[9] = [0.49, 0.22, 0.96];
    points[10] = [0.52, 0.22, 0.96];
    let row = [24, 30, 36, 234, 240, 246]
        .into_iter()
        .map(|frame| {
            let mut sample_points = points;
            sample_points[0] = [0.50, 0.32, 0.95];
            if frame >= 234 {
                sample_points[9] = [0.47 + (frame - 234) as f64 / 150.0, 0.375, 0.95];
            } else if frame == 24 {
                sample_points[9][1] = 0.34;
                sample_points[10][1] = 0.34;
            } else if frame == 36 {
                sample_points[9][1] = 0.235;
                sample_points[10][1] = 0.235;
            }
            let bbox = if frame >= 234 {
                [0.27, 0.15, 0.47, 0.65]
            } else {
                [0.35, 0.17, 0.65, 0.90]
            };
            format!(
                "{}\n",
                json!({"frame":frame,
                "players":[{"box":bbox,"keypoints":sample_points}]})
            )
        })
        .collect::<String>();
    fs::write(pose_dir.join("poses.jsonl"), &row).unwrap();
    let digest = format!("{:x}", Sha256::digest(row.as_bytes()));
    fs::write(
        pose_dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "schema":"volley-native-gpu-pose/1","state":"pose_evidence_complete",
            "pose_run_id":pose_id,"fusion_id":fusion,"project_id":"abc123def456",
            "video":"video.mp4","model_sha256":volley_inference::pose::MODEL_SHA256,
            "source_fusion_sha256":source_sha,"source_identity":identity,
            "file":"poses.jsonl","sha256":digest,"stride":6
        }))
        .unwrap(),
    )
    .unwrap();
    let tracked = TouchFrame {
        frame_index: 31,
        players: vec![TouchPlayer {
            track_id: 8,
            score: 0.90,
            touch_probability: Some(0.94),
            bbox_xyxy_norm: [0.35, 0.17, 0.65, 0.90],
        }],
        selected_ball: None,
    };
    let block: Vec<TouchFrame> = (24..=36)
        .map(|frame_index| {
            let mut frame = tracked.clone();
            frame.frame_index = frame_index;
            let ball_x = if frame_index <= 31 {
                0.43 + (frame_index - 24) as f64 * 0.01
            } else {
                0.50 - (frame_index - 31) as f64 * 0.01
            };
            frame.selected_ball = Some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.97,
                bbox_xyxy_norm: [ball_x - 0.01, 0.19, ball_x + 0.01, 0.21],
            });
            frame
        })
        .collect();
    let samples = pose_frames(&root, &fusion, &block).unwrap();
    assert_eq!(
        samples
            .iter()
            .map(|frame| frame.frame_index)
            .collect::<Vec<_>>(),
        (24..=36).collect::<Vec<_>>()
    );
    for sample in &samples {
        assert_eq!(sample.players[0].track_id, 8);
        assert_eq!(
            sample.players[0].interpolated,
            ![24, 30, 36].contains(&sample.frame_index),
        );
    }
    assert!(samples[7].players[0].keypoints[9][1] > 0.22);
    assert!(samples[7].players[0].keypoints[9][1] < 0.26);
    let mut events = vec![PhysicalTouchCandidate {
        frame_index: 31,
        provisional_track_id: Some(8),
        probability: 0.94,
        ball_x_px: 326.0,
        ball_y_px: 75.0,
        motion_frame_index: 31,
        direction_change_deg: 80.0,
        speed_before_px_frame: 7.0,
        speed_after_px_frame: 13.0,
        velocity_residual_px_frame: 12.0,
        technique: "unknown_touch",
        court: None,
        action_prediction: Some(ActionPrediction {
            kind: ActionKind::Attack,
            evidence_score: 0.87,
            method: PredictionMethod::ContactGeometryV1,
            depth_ratio: -0.1,
            posture_ratio: 0.4,
        }),
        physical_motion_supported: true,
        body_contact_supported: false,
        contact_landmark: None,
        contact_pose_sample_frame: None,
        ball_occluded_at_contact: false,
        inferred_body_reach_supported: false,
        athlete_identity_verified: false,
    }];
    let unconfirmed_motion = events[0].clone();
    refine_pose_events(
        &mut events,
        &block,
        640,
        360,
        &root,
        &fusion,
        TouchSettings::default(),
    )
    .unwrap();
    let changed = events[0].action_prediction.as_ref().unwrap();
    assert_eq!(changed.kind, ActionKind::OverheadPass);
    assert_eq!(changed.method, PredictionMethod::PoseKeypointsMotionV1);
    let mut reassigned = vec![unconfirmed_motion.clone()];
    reassigned[0].provisional_track_id = Some(9);
    let mut other_player_block = block.clone();
    for row in &mut other_player_block {
        row.players.push(TouchPlayer {
            track_id: 9,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.70, 0.17, 0.90, 0.90],
        });
    }
    refine_pose_events(
        &mut reassigned,
        &other_player_block,
        640,
        360,
        &root,
        &fusion,
        TouchSettings::default(),
    )
    .unwrap();
    assert_eq!(reassigned[0].provisional_track_id, Some(8));
    assert!(reassigned[0].body_contact_supported);
    assert_eq!(
        reassigned[0].action_prediction.as_ref().map(|p| p.kind),
        Some(ActionKind::OverheadPass)
    );
    let mut pose_optional = vec![unconfirmed_motion];
    pose_optional[0].ball_x_px = 620.0;
    refine_pose_events(
        &mut pose_optional,
        &block,
        640,
        360,
        &root,
        &fusion,
        TouchSettings {
            algorithm: TouchAlgorithm::PoseMotion,
            require_pose: false,
            ..TouchSettings::default()
        },
    )
    .unwrap();
    assert_eq!(
        pose_optional.len(),
        1,
        "motion evidence must survive missing pose"
    );
    assert!(!pose_optional[0].body_contact_supported);
    let mut distant = events.clone();
    distant[0].ball_x_px = 620.0;
    refine_pose_events(
        &mut distant,
        &block,
        640,
        360,
        &root,
        &fusion,
        TouchSettings {
            require_pose: true,
            ..TouchSettings::default()
        },
    )
    .unwrap();
    assert!(distant.is_empty());
    let mut close = events.clone();
    refine_pose_events(
        &mut close,
        &block,
        640,
        360,
        &root,
        &fusion,
        TouchSettings {
            require_pose: true,
            ..TouchSettings::default()
        },
    )
    .unwrap();
    assert_eq!(close.len(), 1);
    // A different fusion cannot borrow the saved pose from this one.
    refine_pose_events(
        &mut events,
        &[tracked],
        640,
        360,
        &root,
        &"c".repeat(32),
        TouchSettings::default(),
    )
    .unwrap();
    assert_eq!(
        events[0].action_prediction.as_ref().unwrap().method,
        PredictionMethod::PoseKeypointsMotionV1
    );
    let (source_bytes, source_sha) = sample_frames(true, 240);
    let source = root.join("tracked.jsonl");
    fs::write(&source, source_bytes).unwrap();
    let (_, count, _) = detect_stream_with_pose(
        &source,
        &root.join("pose-contacts.jsonl"),
        &source_sha,
        630,
        640,
        360,
        TouchSettings {
            algorithm: TouchAlgorithm::PoseMotion,
            ..TouchSettings::default()
        },
        true,
        Some((&root, &fusion, true)),
        None,
        None,
        &[],
        None,
        None,
        None,
        &[],
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(count, 1);
    for algorithm in [TouchAlgorithm::Legacy, TouchAlgorithm::PoseMotion] {
        let output = root.join(format!("rally-cut-{algorithm:?}.jsonl"));
        detect_stream_with_pose(
            &source,
            &output,
            &source_sha,
            630,
            640,
            360,
            TouchSettings {
                algorithm,
                ..TouchSettings::default()
            },
            true,
            Some((&root, &fusion, true)),
            None,
            None,
            &[],
            None,
            None,
            None,
            &[240],
            None,
            None,
            None,
        )
        .unwrap();
        let near: Vec<Value> = fs::read_to_string(output)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .filter(|v| v["frame_index"].as_u64().unwrap().abs_diff(240) <= 5)
            .collect();
        assert!(
            near.is_empty(),
            "rally boundary cannot become {algorithm:?} touch: {near:?}"
        );
    }
    let _ = fs::remove_dir_all(root);
}

fn sample_frames(curve: bool, impact: u64) -> (Vec<u8>, String) {
    let mut bytes = Vec::new();
    for i in 0..630_u64 {
        let x = if i < impact - 40 {
            0.20
        } else if curve && i >= impact {
            0.50 - (i - impact).min(40) as f64 * 0.0075
        } else {
            0.20 + (i - (impact - 40)).min(80) as f64 * 0.0075
        };
        let y = 0.36;
        let candidate = Candidate {
            frame_index: i,
            class_name: "player".into(),
            score: 0.95,
            bbox_xyxy_norm: [0.27, 0.15, 0.47, 0.65],
            query_index: Some(0),
            touch_probability: Some(if (impact - 3..=impact + 3).contains(&i) {
                0.97
            } else {
                0.01
            }),
            head_point_norm: None,
        };
        let ball = Candidate {
            frame_index: i,
            class_name: "ball".into(),
            score: 0.92,
            bbox_xyxy_norm: [x, y, x + 0.02, y + 0.03],
            query_index: None,
            touch_probability: None,
            head_point_norm: None,
        };
        let row = json!({
            "frame_index":i,
            "tracked_players":[{"track_id":1,"detection":candidate,"is_verified_athlete":false}],
            "selected_ball":{"source_model":"vballnet","detection":ball},
            "track_ids_provisional":true,"confirmed_athlete_identities":false,
            "touches_confirmed":false,
        });
        bytes.extend(serde_json::to_vec(&row).unwrap());
        bytes.push(b'\n');
    }
    let sha = format!("{:x}", Sha256::digest(&bytes));
    (bytes, sha)
}
#[test]
fn primary_attribution_preserves_detector_frames_despite_threshold_gap_and_surface_proximity() {
    let root = std::env::temp_dir().join(format!("touch-fixed-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.jsonl");
    let (bytes, sha) = sample_frames(true, 320);
    fs::write(&source, bytes).unwrap();
    let stage = ground_stage::PrimaryTouchDetection {
        serves: BTreeMap::from([(285, 317)]),
        contacts: vec![volley_core::motion::GroundContact {
            frame: 324,
            landing: "out".into(),
            position: [0.5, 0.4],
        }],
        net: vec![volley_core::motion::NetContact {
            frame: 323,
            position: [0.5, 0.4],
        }],
        breaks: [318, 319, 320, 322]
            .into_iter()
            .map(|frame| volley_core::motion::TrajectoryBreak {
                frame,
                position: if frame == 322 {
                    [639.0, 355.0]
                } else {
                    [270.0, 130.0]
                },
                motion: volley_core::motion::MotionEvidence {
                    motion_frame: frame,
                    speed_before: 14.0,
                    speed_after: 12.0,
                    angle: if frame == 319 { 10.0 } else { 145.0 },
                    residual: if frame == 319 { 2.0 } else { 24.0 },
                },
                fit_error: 4.0,
                before_frames: vec![frame - 1],
                after_frames: vec![frame + 1],
                contact_observed: true,
            })
            .collect(),
        summary: Value::Null,
        trajectory_detector_version: String::new(),
    };
    let output = root.join("out.jsonl");
    let (_, emitted, _) = detect_stream_with_pose(
        &source,
        &output,
        &sha,
        630,
        640,
        360,
        TouchSettings {
            threshold: 1.0,
            ..Default::default()
        },
        true,
        None,
        None,
        None,
        &[],
        None,
        None,
        Some(&stage),
        &[0, 285],
        Some(&[(285, 365)]),
        None,
        None,
    )
    .unwrap();
    assert_eq!(emitted, 4);
    let rows = fs::read_to_string(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter()
            .map(|row| row["frame_index"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [318, 319, 320, 322]
    );
    assert_eq!(rows[0]["provisional_track_id"], 1);
    assert!(rows[3]["provisional_track_id"].is_null());
    let saved: Value = serde_json::from_slice(
        &fs::read(root.join("initial_serve_proposals.partial.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["initial_serve_proposals"][0]["trajectory_start_frame"],
        317
    );
    assert_eq!(saved["net_contacts"][0]["frame"], 323);
    assert_eq!(saved["ground_contacts"][0]["frame"], 324);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn scoped_touch_replay_only_processes_primary_rally_frames() {
    let root = std::env::temp_dir().join(format!("touch-primary-scope-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.jsonl");
    let (bytes, sha) = sample_frames(true, 320);
    fs::write(&source, bytes).unwrap();
    let mut progress = Vec::new();
    let (_, emitted, _) = detect_stream_with_pose(
        &source,
        &root.join("inside.jsonl"),
        &sha,
        630,
        640,
        360,
        TouchSettings::default(),
        true,
        None,
        None,
        None,
        &[],
        None,
        None,
        None,
        &[],
        Some(&[(10, 90), (285, 365)]),
        Some(&mut |done, total, _classified, _assigned| {
            progress.push((done, total));
            Ok(())
        }),
        None,
    )
    .unwrap();
    assert_eq!(progress, vec![(81, 162), (162, 162)]);
    assert!(emitted > 0);
    for row in fs::read_to_string(root.join("inside.jsonl"))
        .unwrap()
        .lines()
    {
        let event: Value = serde_json::from_str(row).unwrap();
        let index = event["frame_index"].as_u64().unwrap();
        assert!((10..=90).contains(&index) || (285..=365).contains(&index));
    }
    let mut outside_progress = Vec::new();
    let (_, outside, _) = detect_stream_with_pose(
        &source,
        &root.join("outside.jsonl"),
        &sha,
        630,
        640,
        360,
        TouchSettings::default(),
        true,
        None,
        None,
        None,
        &[],
        None,
        None,
        None,
        &[],
        Some(&[(0, 80), (450, 530)]),
        Some(&mut |done, total, _classified, _assigned| {
            outside_progress.push((done, total));
            Ok(())
        }),
        None,
    )
    .unwrap();
    assert_eq!(outside_progress, vec![(81, 162), (162, 162)]);
    assert_eq!(outside, 0);
    let mut empty_progress = Vec::new();
    let (_, empty, _) = detect_stream_with_pose(
        &source,
        &root.join("empty.jsonl"),
        &sha,
        630,
        640,
        360,
        TouchSettings::default(),
        true,
        None,
        None,
        None,
        &[],
        None,
        None,
        None,
        &[],
        Some(&[]),
        Some(&mut |done, total, _classified, _assigned| {
            empty_progress.push((done, total));
            Ok(())
        }),
        None,
    )
    .unwrap();
    assert_eq!(empty, 0);
    assert!(empty_progress.is_empty());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn chunked_replay_verifies_sha_and_does_not_invent_straight_flight_touch() {
    let root = std::env::temp_dir().join(format!("touch-replay-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.jsonl");
    let (bytes, sha) = sample_frames(true, 320);
    fs::write(&source, bytes).unwrap();
    let (result_sha, events, raw) = detect_stream(
        &source,
        &root.join("out.jsonl"),
        &sha,
        630,
        640,
        360,
        TouchSettings::default(),
    )
    .unwrap();
    assert!(events <= raw);
    assert!(events >= 1, "Expected synthetic reversal candidate");
    let written = fs::read(root.join("out.jsonl")).unwrap();
    assert_eq!(result_sha, format!("{:x}", Sha256::digest(&written)));
    let (straight, straight_hash) = sample_frames(false, 320);
    fs::write(&source, straight).unwrap();
    let (_digest, straight_events, _) = detect_stream(
        &source,
        &root.join("straight.jsonl"),
        &straight_hash,
        630,
        640,
        360,
        TouchSettings::default(),
    )
    .unwrap();
    assert_eq!(straight_events, 0);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn touch_crosses_chunk_boundaries_once_and_cpu_threshold_replays() {
    let root = std::env::temp_dir().join(format!("touch-seams-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    // The seam check must use a physically reachable trajectory reversal,
    // not a confidence-only peak rejected by motion-first detection.
    let reference = TouchSettings {
        min_gap: 10,
        max_reach_ratio: 0.70,
        min_interval_sec: 0.35,
        ..TouchSettings::default()
    };
    for impact in [240_u64, 479_u64] {
        let (bytes, sha) = sample_frames(true, impact);
        let source = root.join(format!("source-{impact}.jsonl"));
        fs::write(&source, bytes).unwrap();
        let path = root.join(format!("default-{impact}.jsonl"));
        let (_, events, _) = detect_stream(&source, &path, &sha, 630, 640, 360, reference).unwrap();
        assert_eq!(
            events, 1,
            "Touch should appear exactly once near chunk border {impact}"
        );
        let rows = fs::read_to_string(path).unwrap();
        let parsed = rows
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0]["frame_index"].as_u64().unwrap().abs_diff(impact) <= 4);
        let strict = TouchSettings {
            threshold: 0.99,
            ..reference
        };
        let (_, strict_events, _) = detect_stream(
            &source,
            &root.join(format!("strict-{impact}.jsonl")),
            &sha,
            630,
            640,
            360,
            strict,
        )
        .unwrap();
        assert_eq!(
            strict_events, 0,
            "A CPU threshold rerun must not reuse outdated contact decisions"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_checksum_or_truncated_rows_rejected() {
    let root = std::env::temp_dir().join(format!("touch-bad-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let (bytes, sha) = sample_frames(true, 320);
    let source = root.join("raw.jsonl");
    fs::write(&source, &bytes).unwrap();
    let err = detect_stream(
        &source,
        &root.join("bad.jsonl"),
        &"0".repeat(64),
        630,
        640,
        360,
        TouchSettings::default(),
    )
    .unwrap_err();
    assert!(err.contains("SHA-256"));
    fs::write(&source, &bytes[..bytes.len() / 2]).unwrap();
    assert!(detect_stream(
        &source,
        &root.join("truncated.jsonl"),
        &sha,
        630,
        640,
        360,
        TouchSettings::default()
    )
    .is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn offscreen_serve_recovers_stable_opening_after_transient_depth_crossing() {
    let court = CourtTransform::new([[-0.2, 0.9], [-0.2, 0.1], [1.2, 0.1], [1.2, 0.9]]).unwrap();
    let ball_y = [0.47, 0.53, 0.46, 0.42, 0.39, 0.36, 0.33, 0.30];
    let mut frames = (100..190)
        .map(|frame_index| {
            let offset = (frame_index - 100) as usize;
            let mut players = vec![TouchPlayer {
                track_id: 7,
                score: 0.9,
                bbox_xyxy_norm: [0.45, 0.23, 0.49, 0.35],
                touch_probability: None,
            }];
            if offset >= 21 {
                let x = ((offset - 21) as f64 * 0.008).min(0.20);
                players.push(TouchPlayer {
                    track_id: 42,
                    score: 0.9,
                    bbox_xyxy_norm: [x, 0.67, x + 0.06, 0.79],
                    touch_probability: None,
                });
            }
            TouchFrame {
                frame_index,
                players,
                selected_ball: ball_y.get(offset).map(|&y| {
                    let x = 0.005 + offset as f64 * 0.035;
                    TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [(x - 0.005).max(0.0), y - 0.005, x + 0.005, y + 0.005],
                    }
                }),
            }
        })
        .collect::<Vec<_>>();
    let proposal = initial_serve_proposal(&frames, 100, TouchSettings::default(), Some(&court));
    assert_eq!(proposal.provisional_track_id, Some(42));
    assert_eq!(proposal.trajectory_start_frame, Some(100));
    assert_eq!(proposal.first_crossing_frame, None);
    for frame in &mut frames[21..] {
        let mut other = frame.players[1].clone();
        other.track_id = 43;
        frame.players.push(other);
    }
    let ambiguous = initial_serve_proposal(&frames, 100, TouchSettings::default(), Some(&court));
    assert_eq!(ambiguous.provisional_track_id, None);
    for frame in &mut frames {
        frame.players.retain(|p| p.track_id != 43);
        for player in &mut frame.players {
            let [a, b, c, d] = player.bbox_xyxy_norm;
            player.bbox_xyxy_norm = [a, 1.0 - d, c, 1.0 - b];
        }
        if let Some(ball) = &mut frame.selected_ball {
            let [a, b, c, d] = ball.bbox_xyxy_norm;
            ball.bbox_xyxy_norm = [a, 1.0 - d, c, 1.0 - b];
        }
    }
    let reversed = initial_serve_proposal(&frames, 100, TouchSettings::default(), Some(&court));
    assert_eq!(reversed.provisional_track_id, Some(42));
    for frame in &mut frames[21..] {
        let player = &mut frame.players[1];
        let [a, b, c, d] = player.bbox_xyxy_norm;
        player.bbox_xyxy_norm = [1.0 - c, b, 1.0 - a, d];
    }
    let wrong_edge = initial_serve_proposal(&frames, 100, TouchSettings::default(), Some(&court));
    assert_eq!(wrong_edge.provisional_track_id, None);
}

#[test]
fn serve_entry_and_projected_crossing_without_a_fitted_arc() {
    let court = CourtTransform::new([[0.05, 0.9], [0.05, 0.1], [0.95, 0.1], [0.95, 0.9]])
        .unwrap()
        .with_net(Some([[0.05, 0.4], [0.95, 0.4]]))
        .unwrap();
    for delay in [0, 19, 68] {
        let mut frames = serve_entry_fixture(100, delay);
        for (i, f) in frames.iter_mut().enumerate() {
            let y = if i < 30 { 0.6 } else { 0.3 };
            f.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [0.51, y - 0.01, 0.53, y + 0.01];
            if let Some(p) = f.players.get_mut(1) {
                let feet = if delay == 0 { 0.92 } else { 0.86 } - (i as f64 - delay as f64) * 0.004;
                p.bbox_xyxy_norm = [0.49, feet - 0.2, 0.55, feet];
            }
        }
        let propose = |frames: &[TouchFrame]| {
            initial_serve_proposal(frames, 100, TouchSettings::default(), Some(&court))
        };
        let mut proposal = propose(&frames);
        assert_eq!(proposal.provisional_track_id, Some(42));
        assert_eq!(proposal.first_crossing_frame, Some(130));
        let [mut echo, _] = recorded_rebound_and_departure(116);
        assert!(!retain_serve_sequence_event(&mut echo, &proposal));
        echo.frame_index = 125;
        echo.provisional_track_id = Some(7);
        echo.body_contact_supported = true;
        echo.court = court.evidence_for_feet([0.5, 0.3]);
        proposal.observe_reception(&echo);
        assert!(retain_serve_sequence_event(&mut echo, &proposal));
        echo.frame_index = 130;
        assert!(retain_serve_sequence_event(&mut echo, &proposal));
        for f in &mut frames {
            if let Some(mut other) = f.players.get(1).cloned() {
                other.track_id = 43;
                f.players.push(other);
            }
        }
        assert_eq!(propose(&frames).provisional_track_id, None);
    }
}

#[test]
fn detector_serve_uses_clear_strike_position_when_estimated_origin_disagrees() {
    let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
    let mut frames = serve_entry_fixture(100, 100);
    frames.truncate(12);
    for (i, frame) in frames.iter_mut().enumerate() {
        frame.players[0].bbox_xyxy_norm = [0.595, 0.30, 0.645, 0.45];
        let ball_x = 0.62 + i as f64 * 0.01;
        frame.selected_ball.as_mut().unwrap().bbox_xyxy_norm =
            [ball_x - 0.003, 0.327, ball_x + 0.003, 0.333];
    }
    let settings = TouchSettings::default();
    assert!(serve_track_on_origin_side(
        &frames,
        7,
        &court,
        CourtSide::Far
    ));
    assert_eq!(
        initial_serve_proposal(&frames, 100, settings, Some(&court)).provisional_track_id,
        None
    );
    let serve = detector_serve_proposal(&frames, (100, 100), settings, Some(&court));
    assert_eq!(serve.provisional_track_id, Some(7));
    assert!(!serve.identity_verified);
}

fn outermost_serve_court() -> CourtTransform {
    let project = |[x, y, z]: [f64; 3]| {
        let d = 1.0 + 0.05 * x;
        [
            (0.5 + 0.03 * x + 0.04 * y) / d,
            (0.5 - 0.01 * x - 0.09 * z) / d,
        ]
    };
    CourtTransform::new(
        [
            [-9., -4.5, 0.],
            [9., -4.5, 0.],
            [9., 4.5, 0.],
            [-9., 4.5, 0.],
        ]
        .map(project),
    )
    .unwrap()
    .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
    .unwrap()
}

fn outermost_serve_players(roster: &[(u64, f64, f64)]) -> Vec<TouchPlayer> {
    let project = |[x, y, z]: [f64; 3]| {
        let d = 1.0 + 0.05 * x;
        [
            (0.5 + 0.03 * x + 0.04 * y) / d,
            (0.5 - 0.01 * x - 0.09 * z) / d,
        ]
    };
    roster
        .iter()
        .map(|&(track_id, x, y)| {
            let [cx, bottom] = project([x, y, 0.]);
            let top = project([x, y, 1.8])[1];
            TouchPlayer {
                track_id,
                score: 0.9,
                bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                touch_probability: None,
            }
        })
        .collect()
}

fn tossed_serve_ball(frame_index: u64) -> Option<TouchBall> {
    let project = |[x, y, z]: [f64; 3]| {
        let d = 1.0 + 0.05 * x;
        [
            (0.5 + 0.03 * x + 0.04 * y) / d,
            (0.5 - 0.01 * x - 0.09 * z) / d,
        ]
    };
    let t = frame_index as f64 / 30.;
    let (x, z) = if t <= 0.15 {
        (8.4 + 1.5 * t, 2.2 + 3.0 * t)
    } else {
        let s = t - 0.15;
        (8.625 - 14.0 * s, 2.65 + 2.0 * s - 4.905 * s * s)
    };
    let [bx, by] = project([x, 1.2, z.max(0.0)]);
    (by >= 0.0 && (0.0..=1.0).contains(&bx) && (0.0..=1.0).contains(&by)).then_some(TouchBall {
        source_model: "vballnet".into(),
        score: 0.9,
        bbox_xyxy_norm: [bx - 0.003, by - 0.003, bx + 0.003, by + 0.003],
    })
}

#[test]
fn visible_tossed_serve_links_outermost_track_behind_baseline() {
    let court = outermost_serve_court();
    let frames = (0..40)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: outermost_serve_players(&[(7, 8.4, 0.), (8, 4., 1.), (9, -5., -1.)]),
            selected_ball: tossed_serve_ball(frame_index),
        })
        .collect::<Vec<_>>();
    let settings = TouchSettings::default();
    assert_eq!(
        serve_attribution_origin(&frames, 0, &court, settings.min_ball_score, None)
            .map(|(_, side, _)| side),
        Some(CourtSide::Near)
    );
    assert!(visible_launch_players(&frames, 0, settings.min_ball_score, |_| true).is_empty());
    let proposal = initial_serve_proposal(&frames, 0, settings, Some(&court));
    assert_eq!(proposal.provisional_track_id, Some(7));
    assert_eq!(proposal.trajectory_start_frame, Some(3));
    assert!(proposal.first_crossing_frame.is_some());
    assert!(!proposal.identity_verified);
}

#[test]
fn visible_serve_with_occluded_strike_links_outermost_track() {
    let court = outermost_serve_court();
    let frames = (0..50)
        .map(|frame_index| {
            let ball = if frame_index < 10 {
                tossed_serve_ball(frame_index)
            } else if frame_index >= 17 {
                tossed_serve_ball(frame_index - 12)
            } else {
                None
            };
            TouchFrame {
                frame_index,
                players: outermost_serve_players(&[(7, 8.4, 0.), (8, 4., 1.), (9, -5., -1.)]),
                selected_ball: ball,
            }
        })
        .collect::<Vec<_>>();
    let settings = TouchSettings::default();
    let serve = detector_serve_proposal(&frames, (0, 10), settings, Some(&court));
    assert_eq!(serve.provisional_track_id, Some(7));
    assert_eq!(serve.trajectory_start_frame, Some(10));
    assert!(!serve.identity_verified);
}

#[test]
fn outermost_serve_fallback_requires_back_zone_and_clear_lead() {
    let court = outermost_serve_court();
    let settings = TouchSettings::default();
    let inside = (0..40)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: outermost_serve_players(&[(7, 5.0, 0.), (8, 4., 1.), (9, -5., -1.)]),
            selected_ball: tossed_serve_ball(frame_index),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        initial_serve_proposal(&inside, 0, settings, Some(&court)).provisional_track_id,
        None
    );
    let ambiguous = (0..40)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: outermost_serve_players(&[
                (7, 8.4, 0.),
                (10, 8.2, -1.5),
                (8, 4., 1.),
                (9, -5., -1.),
            ]),
            selected_ball: tossed_serve_ball(frame_index),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        initial_serve_proposal(&ambiguous, 0, settings, Some(&court)).provisional_track_id,
        None
    );
}

#[test]
fn confirmed_serve_always_ranks_outermost_player() {
    let court = outermost_serve_court();
    let settings = TouchSettings::default();
    let inside = (0..40)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: outermost_serve_players(&[(7, 5.0, 0.), (8, 4., 1.), (9, -5., -1.)]),
            selected_ball: tossed_serve_ball(frame_index),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        detector_serve_proposal(&inside, (0, 10), settings, Some(&court)).provisional_track_id,
        Some(7)
    );
    let ambiguous = (0..40)
        .map(|frame_index| TouchFrame {
            frame_index,
            players: outermost_serve_players(&[
                (7, 8.4, 0.),
                (10, 8.2, -1.5),
                (8, 4., 1.),
                (9, -5., -1.),
            ]),
            selected_ball: tossed_serve_ball(frame_index),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        detector_serve_proposal(&ambiguous, (0, 10), settings, Some(&court)).provisional_track_id,
        Some(7)
    );
}

#[test]
fn detector_serve_preserves_late_entry_despite_visible_opponent_near_baseline() {
    let court = CourtTransform::new([[-0.2, 0.9], [-0.2, 0.1], [1.2, 0.1], [1.2, 0.9]]).unwrap();
    let mut frames = serve_entry_fixture(100, 21);
    for frame in &mut frames {
        frame.players[0].bbox_xyxy_norm = [0.45, 0.03, 0.49, 0.13];
        let offset = (frame.frame_index - 100) as f64;
        let y = 0.47 - offset.min(7.) * 0.02;
        frame.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [0.0, y - 0.005, 0.01, y + 0.005];
    }
    let serve =
        detector_serve_proposal(&frames, (100, 100), TouchSettings::default(), Some(&court));
    assert_eq!(serve.provisional_track_id, Some(42));
    assert_eq!(serve.trajectory_start_frame, Some(100));
}

#[test]
fn detector_serve_prefers_visible_server_at_trajectory_start_over_later_receiver() {
    let court = outermost_serve_court();
    let frames = (0..50)
        .map(|frame_index| {
            let players = outermost_serve_players(&[(7, 8.4, 0.), (8, 4., 1.), (9, -5., -1.)]);
            let selected_ball = if frame_index < 25 {
                tossed_serve_ball(frame_index)
            } else {
                let [a, b, c, d] = players[2].bbox_xyxy_norm;
                let x = (a + c) * 0.5;
                let y = b + 0.2 * (d - b);
                Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                })
            };
            TouchFrame {
                frame_index,
                players,
                selected_ball,
            }
        })
        .collect::<Vec<_>>();
    let serve = detector_serve_proposal(&frames, (0, 25), TouchSettings::default(), Some(&court));
    assert_eq!(serve.provisional_track_id, Some(7));
    assert_eq!(serve.trajectory_start_frame, Some(25));
    assert!(!serve.identity_verified);
}

#[test]
fn confirmed_serve_follows_entry_on_launch_side_after_gap() {
    let court = outermost_serve_court();
    let mut frames = (0..60)
        .map(|frame_index| TouchFrame {
            frame_index,
            selected_ball: if frame_index < 8 {
                None
            } else {
                tossed_serve_ball(frame_index - 8)
            },
            players: outermost_serve_players(&[(3, 4., 1.), (4, -6., 0.)]),
        })
        .collect::<Vec<_>>();
    for row in &mut frames[22..] {
        row.players
            .extend(outermost_serve_players(&[(8, 6., 0.), (9, -8., 1.)]));
    }
    assert_eq!(super::serve::remaining_server(&frames, 12, &court), Some(8));
    for row in &mut frames {
        row.players.clear();
    }
    assert_eq!(
        detector_serve_proposal(&frames, (0, 12), TouchSettings::default(), Some(&court))
            .provisional_track_id,
        None
    );
}

#[test]
fn server_count_excludes_unassigned_proposals() {
    let rows = serde_json::json!([{"provisional_track_id":15},{"provisional_track_id":null},{"provisional_track_id":15}]);
    assert_eq!(super::assigned_servers(&rows), 2);
}
