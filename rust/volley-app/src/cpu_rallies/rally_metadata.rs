use serde_json::{json, Value};
use std::collections::BTreeMap;
use volley_core::{
    court_geometry::{CourtSide, CourtTransform},
    rally_score::{scoring_landing, scoring_landing_with_observed_box, winning_side},
};

pub(crate) fn score_landing<'a>(
    outcome: &'a str,
    position: Option<[f64; 2]>,
    court: Option<&CourtTransform>,
    frame: u64,
    source: Option<(&std::path::Path, &str, u64)>,
) -> Result<&'a str, String> {
    let landing = scoring_landing(outcome, position, court);
    if landing != "line_uncertain" || position.is_none() || court.is_none() {
        return Ok(landing);
    }
    let Some((path, sha, total)) = source else {
        return Ok(landing);
    };
    let mut observed = None;
    crate::native_preview_overlay::for_each_verified_scoped_frame(
        path,
        sha,
        total,
        &[(frame, frame)],
        |item| {
            if let Some((index, bytes)) = item {
                let row: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
                if row["frame_index"].as_u64() != Some(index) {
                    return Err("Invalid rally score source frame".into());
                }
                let ball = &row["selected_ball"]["detection"];
                if ball["frame_index"].as_u64() == Some(index)
                    && ball["class_name"] == "ball"
                    && ball["score"].as_f64().is_some_and(|score| score >= 0.35)
                {
                    if let Ok([x1, y1, x2, y2]) =
                        serde_json::from_value::<[f64; 4]>(ball["bbox_xyxy_norm"].clone())
                    {
                        if [x1, y1, x2, y2].iter().all(|v| (0.0..=1.0).contains(v))
                            && x1 < x2
                            && y1 < y2
                        {
                            observed = Some([x1, y1, x2, y2]);
                        }
                    }
                }
            }
            Ok(())
        },
    )?;
    Ok(scoring_landing_with_observed_box(
        outcome, position, court, observed,
    ))
}

#[cfg(test)]
fn refresh_floor_winner(metadata: &mut Value, landing: &str) {
    if matches!(landing, "near_half" | "far_half" | "line_uncertain") {
        metadata["winning_team"] = json!(winning_side(Some(landing), None).map(team_label));
    }
}
fn team_label(side: CourtSide) -> &'static str {
    match side {
        CourtSide::Near => "team_1",
        CourtSide::Far => "team_2",
    }
}

pub(crate) fn parse_initial_serves(
    data: &Value,
    manifest: &Value,
    intervals: &[(u64, u64)],
) -> Result<BTreeMap<u64, (u64, Option<u64>)>, String> {
    let mut result = BTreeMap::new();
    if data["initial_serve_proposals"].is_null()
        && manifest["initial_serve_proposal_count"].is_null()
    {
        return Ok(result);
    }
    let rows = data["initial_serve_proposals"]
        .as_array()
        .ok_or("Invalid initial serve proposals")?;
    if manifest["initial_serve_proposal_count"].as_u64() != Some(rows.len() as u64)
        || rows.len() > intervals.len()
    {
        return Err("Initial serve count mismatch".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for row in rows {
        let start = row["rally_start_frame"]
            .as_u64()
            .ok_or("Invalid initial serve start")?;
        let index = intervals
            .binary_search_by_key(&start, |&(from, _)| from)
            .map_err(|_| "Initial serve is outside rally intervals")?;
        let at = row["trajectory_start_frame"].as_u64();
        let id = row["provisional_track_id"].as_u64();
        if !seen.insert(start)
            || row["kind"] != "serve"
            || row["source"] != "rally_trajectory_start_v1"
            || row["identity_verified"] != false
            || (!row["trajectory_start_frame"].is_null() && at.is_none())
            || (!row["provisional_track_id"].is_null() && id.is_none())
            || at.is_some_and(|at| {
                at < start
                    || at > intervals[index].1
                    || at >= start.saturating_add(crate::cpu_touches::INITIAL_SERVE_SEARCH_FRAMES)
            })
            || id.is_some_and(|id| id == 0 || id > i64::MAX as u64 || at.is_none())
        {
            return Err("Invalid initial serve proposal".into());
        }
        result.insert(start, (at.unwrap_or(start), id));
    }
    Ok(result)
}

pub(crate) fn include_initial_serve(
    metadata: &mut Value,
    roster: &[u64],
    interval: (u64, u64),
    first_floor: Option<u64>,
    offset_sec: f64,
    serve: Option<(u64, Option<u64>)>,
) {
    let Some((at, id)) = serve else { return };
    if !(interval.0..=interval.1).contains(&at) || first_floor.is_some_and(|floor| at >= floor) {
        return;
    }
    let id = id.filter(|id| roster.contains(id));
    let Some(touches) = metadata["touches"].as_array_mut() else {
        return;
    };
    if touches.iter().any(|event| event["kind"] == "serve") {
        return;
    }
    let time = offset_sec + at as f64 / 30.0;
    if let Some(event) = touches.iter_mut().find(|event| {
        id.is_some()
            && event["track_id"].as_u64() == id
            && event["time_sec"]
                .as_f64()
                .is_some_and(|t| (t - time).abs() < 1e-8)
    }) {
        event["kind"] = json!("serve");
    } else {
        let index =
            touches.partition_point(|event| event["time_sec"].as_f64().is_some_and(|t| t < time));
        touches.insert(index, json!({"track_id":id,"kind":"serve","time_sec":time}));
    }
}

pub(crate) fn missing_floor_winner(
    surfaces: &std::collections::VecDeque<volley_core::rally_reconstruction::SurfaceEventProposal>,
    observed: &[(u64, Option<u64>, &str)],
    sides: &BTreeMap<u64, CourtSide>,
    court: &CourtTransform,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    end: u64,
) -> Option<&'static str> {
    let &(frame, id, _) = observed.last()?;
    if surfaces
        .iter()
        .any(|event| event.surface == "floor" || event.frame_index >= frame)
    {
        return None;
    }
    let side = *sides.get(&id?)?;
    let points = motion
        .points
        .get(usize::try_from(frame).ok()?..=usize::try_from(end).ok()?)?;
    volley_core::rally_score::terminal_deflection_winner(court, points, side)
        .or_else(|| volley_core::rally_score::projected_landing_winner(court, points, side))
        .map(team_label)
}

pub(crate) fn net_return_winner(
    surfaces: &std::collections::VecDeque<volley_core::rally_reconstruction::SurfaceEventProposal>,
    observed: &[(u64, Option<u64>, &str)],
    sides: &BTreeMap<u64, CourtSide>,
    court: &CourtTransform,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
) -> Option<&'static str> {
    let floor = surfaces.iter().find(|event| event.surface == "floor")?;
    let net = surfaces
        .iter()
        .rev()
        .find(|event| event.surface == "net" && event.frame_index < floor.frame_index)?;
    let &(touch, id, _) = observed
        .iter()
        .rev()
        .find(|(frame, _, _)| *frame < floor.frame_index)?;
    if touch >= net.frame_index
        || net.frame_index - touch > 30
        || floor.frame_index - net.frame_index > 30
        || floor.evidence != "trajectory_ground_contact_after_net_v1"
    {
        return None;
    }
    let side = *sides.get(&id?)?;
    let start = usize::try_from(net.frame_index).ok()?;
    let end = usize::try_from(floor.frame_index).ok()?;
    let points = motion.points.get(start..=end)?;
    if !volley_core::rally_score::failed_net_return(court, points) {
        return None;
    }
    Some(team_label(volley_core::rally_score::opponent(side)))
}

pub(crate) fn below_tape_floor_winner(
    surfaces: &std::collections::VecDeque<volley_core::rally_reconstruction::SurfaceEventProposal>,
    observed: &[(u64, Option<u64>, &str)],
    sides: &BTreeMap<u64, CourtSide>,
    court: &CourtTransform,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
) -> Option<&'static str> {
    let floor = surfaces.iter().find(|event| event.surface == "floor")?;
    if !matches!(floor.outcome, "near_half" | "far_half" | "line_uncertain") {
        return None;
    }
    let &(touch, id, _) = observed
        .iter()
        .rev()
        .find(|(frame, _, _)| *frame < floor.frame_index)?;
    let side = *sides.get(&id?)?;
    let points = motion
        .points
        .get(usize::try_from(touch).ok()?..=usize::try_from(floor.frame_index).ok()?)?;
    volley_core::rally_score::terminal_below_tape_no_crossing(court, points, floor.position?)
        .then(|| team_label(volley_core::rally_score::opponent(side)))
}

pub(crate) fn uncertain_floor_no_crossing_winner(
    surfaces: &std::collections::VecDeque<volley_core::rally_reconstruction::SurfaceEventProposal>,
    observed: &[(u64, Option<u64>, &str)],
    sides: &BTreeMap<u64, CourtSide>,
    court: &CourtTransform,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
) -> Option<&'static str> {
    let floor = surfaces.iter().find(|event| event.surface == "floor")?;
    if floor.outcome != "line_uncertain" {
        return None;
    }
    let &(touch, id, _) = observed
        .iter()
        .rev()
        .find(|(frame, _, _)| *frame < floor.frame_index)?;
    let side = *sides.get(&id?)?;
    let points = motion
        .points
        .get(usize::try_from(touch).ok()?..=usize::try_from(floor.frame_index).ok()?)?;
    volley_core::rally_score::terminal_flight_stayed_on_side(court, points, floor.position?, side)
        .then(|| team_label(volley_core::rally_score::opponent(side)))
}

pub(super) fn listed_touches(
    roster: &[u64],
    observed: &[(u64, Option<u64>, &str)],
    offset_sec: f64,
) -> Vec<Value> {
    observed
        .iter()
        .map(|(frame, id, kind)| {
            let track = id.filter(|id| roster.contains(id));
            json!({"track_id":track,"kind":kind,"time_sec":offset_sec + *frame as f64 / 30.0})
        })
        .collect()
}

pub(crate) fn build(
    start: u64,
    end: u64,
    sides: &BTreeMap<u64, CourtSide>,
    roster: &[u64],
    observed: &[(u64, Option<u64>, &str)],
    floor: Option<(u64, &str)>,
    offset_sec: f64,
) -> Value {
    let team = |side| {
        roster
            .iter()
            .copied()
            .filter(|id| sides.get(id) == Some(&side))
            .collect::<Vec<_>>()
    };
    let team_1 = team(CourtSide::Near);
    let team_2 = team(CourtSide::Far);
    let last_touch = observed
        .iter()
        .rev()
        .find(|(frame, id, _)| {
            id.is_some() && (start..=end).contains(frame) && floor.is_none_or(|(at, _)| *frame < at)
        })
        .and_then(|(_, id, _)| {
            id.and_then(|id| roster.contains(&id).then(|| sides.get(&id)).flatten())
                .copied()
        });
    let winner = winning_side(floor.map(|(_, outcome)| outcome), last_touch);
    let touches = listed_touches(roster, observed, offset_sec);
    json!({
        "start_frame":start,
        "end_frame":end,
        "team_1":team_1,
        "team_2":team_2,
        "touches":touches,
        "winning_team":winner.map(team_label)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn projected_landing_only_replaces_the_missing_floor_fallback() {
        let court = CourtTransform::new([[-0.45, 1.0], [0.23, 0.34], [0.67, 0.33], [1.4, 0.94]])
            .unwrap()
            .with_net(Some([[0.01, 0.35], [0.86, 0.33]]))
            .unwrap()
            .with_camera_dimensions([2160, 3840]);
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: (0..=60)
                .map(|i| {
                    let t = i as f64 / 30.0;
                    court.project_world([2.0 - 4.0 * t, 1.0 - t, 1.5 + 9.5 * t - 4.905 * t * t])
                })
                .collect(),
            interpolated: vec![false; 61],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 61,
            observed_frames: 61,
        };
        let observed = [(0, Some(16), "dig")];
        let sides = BTreeMap::from([(16, CourtSide::Far)]);
        let mut events = std::collections::VecDeque::new();
        let score =
            |events: &_| missing_floor_winner(events, &observed, &sides, &court, &motion, 60);
        assert_eq!(score(&events), Some("team_2"));
        events.push_back(volley_core::rally_reconstruction::SurfaceEventProposal {
            frame_index: 60,
            surface: "floor",
            outcome: "out",
            evidence: "trajectory_ground_contact_after_net_v1",
            position: None,
            provisional: true,
        });
        assert_eq!(score(&events), None);
    }

    #[test]
    fn net_return_awards_opponent_only_without_intervening_touch() {
        use volley_core::{
            ball_interpolation::StabilizedBallMotion, rally_reconstruction::SurfaceEventProposal,
        };
        let court = CourtTransform::new([[0.1, 0.9], [0.35, 0.3], [0.65, 0.3], [0.9, 0.9]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let event = |frame_index, surface, outcome, evidence| SurfaceEventProposal {
            frame_index,
            surface,
            outcome,
            evidence,
            position: None,
            provisional: true,
        };
        let surfaces = std::collections::VecDeque::from([
            event(
                5,
                "net",
                "possible_deflection",
                "trajectory_deflection_inside_projected_net",
            ),
            event(
                14,
                "floor",
                "near_half",
                "trajectory_ground_contact_after_net_v1",
            ),
        ]);
        let motion = StabilizedBallMotion {
            points: (0..15)
                .map(|i| Some([0.45, 0.3 + f64::from(i) * 0.01]))
                .collect(),
            interpolated: vec![false; 15],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 15,
            observed_frames: 15,
        };
        let sides = BTreeMap::from([(1, CourtSide::Far), (2, CourtSide::Near)]);
        let winner = |observed: &[(u64, Option<u64>, &str)]| {
            net_return_winner(&surfaces, observed, &sides, &court, &motion)
        };
        assert_eq!(winner(&[(2, Some(1), "unknown_touch")]), Some("team_1"));
        assert_eq!(winner(&[(2, Some(2), "attack")]), Some("team_2"));
        assert_eq!(winner(&[(2, Some(1), "attack"), (9, Some(2), "dig")]), None);
        assert_eq!(
            winner(&[(2, Some(1), "attack"), (9, None, "unknown_touch")]),
            None
        );
        assert_eq!(winner(&[(2, None, "attack")]), None);
        let mut recovered = motion.clone();
        recovered.interpolated.fill(true);
        assert_eq!(
            net_return_winner(
                &surfaces,
                &[(2, Some(1), "attack")],
                &sides,
                &court,
                &recovered
            ),
            Some("team_1")
        );
        let mut clear = motion.clone();
        clear.points[8] = Some([0.45, 0.20]);
        assert_eq!(
            net_return_winner(&surfaces, &[(2, Some(1), "attack")], &sides, &court, &clear),
            None
        );
    }

    #[test]
    fn below_tape_floor_without_net_contact_does_not_award_last_hitter() {
        use volley_core::{
            ball_interpolation::StabilizedBallMotion, rally_reconstruction::SurfaceEventProposal,
        };
        let court = CourtTransform::new([[0.1, 0.9], [0.35, 0.3], [0.65, 0.3], [0.9, 0.9]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let floor_position = court.floor_to_image([-0.2, 0.0]).unwrap();
        let points = (0..=9)
            .map(|i| {
                Some([
                    floor_position[0],
                    floor_position[1] - 0.005 * f64::from(9 - i),
                ])
            })
            .collect::<Vec<_>>();
        let surfaces = std::collections::VecDeque::from([SurfaceEventProposal {
            frame_index: 9,
            surface: "floor",
            outcome: "near_half",
            evidence: "trajectory_ground_contact_v3",
            position: Some(floor_position),
            provisional: true,
        }]);
        let motion = StabilizedBallMotion {
            points,
            interpolated: vec![false; 10],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 10,
            observed_frames: 10,
        };
        let sides = BTreeMap::from([(1, CourtSide::Far), (2, CourtSide::Near)]);
        let winner = |observed: &[(u64, Option<u64>, &str)], motion: &StabilizedBallMotion| {
            below_tape_floor_winner(&surfaces, observed, &sides, &court, motion)
        };
        assert_eq!(winner(&[(0, Some(1), "dig")], &motion), Some("team_1"));
        assert_eq!(winner(&[(0, Some(2), "dig")], &motion), Some("team_2"));
        assert_eq!(
            winner(&[(0, Some(1), "dig"), (3, None, "unknown_touch")], &motion),
            None
        );
        let mut clear = motion.clone();
        clear.points[3] = Some([0.5, 0.24]);
        assert_eq!(winner(&[(0, Some(1), "dig")], &clear), None);
        clear.points[3] = None;
        assert_eq!(winner(&[(0, Some(1), "dig")], &clear), None);
    }

    #[test]
    fn uncertain_floor_without_net_contact_uses_terminal_flight_only_for_last_known_side() {
        use volley_core::{
            ball_interpolation::StabilizedBallMotion, rally_reconstruction::SurfaceEventProposal,
        };
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 1.0 + 0.07 * x - 0.046 * z;
            [
                (0.46 + 0.035 * x + 0.07 * y - 0.024 * z) / depth,
                (0.46 + 0.012 * x - 0.059 * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9.0, -4.5, 0.0],
                [9.0, -4.5, 0.0],
                [9.0, 4.5, 0.0],
                [-9.0, 4.5, 0.0],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0.0, -4.5, 2.43], [0.0, 4.5, 2.43]].map(project)))
        .unwrap();
        let sides = BTreeMap::from([(1, CourtSide::Near), (2, CourtSide::Far)]);
        for (start, end, id, winner) in [(-3.0, -0.35, 1, "team_2"), (3.0, 0.35, 2, "team_1")] {
            let points = (0..=30)
                .map(|i| {
                    let t = f64::from(i) / 30.0;
                    Some(project([
                        start + (end - start) * t,
                        0.5,
                        1.5 + 3.51 * t - 4.905 * t * t,
                    ]))
                })
                .collect::<Vec<_>>();
            let floor = SurfaceEventProposal {
                frame_index: 30,
                surface: "floor",
                outcome: "line_uncertain",
                evidence: "trajectory_ground_contact_v3",
                position: points[30],
                provisional: true,
            };
            let mut surfaces = std::collections::VecDeque::from([floor]);
            let motion = StabilizedBallMotion {
                points,
                interpolated: vec![true; 31],
                rejected_frames: Vec::new(),
                flight_refined_frames: Vec::new(),
                confidence_frames: 0,
                observed_frames: 0,
            };
            let contact = [(0, Some(id), "dig")];
            assert_eq!(
                uncertain_floor_no_crossing_winner(&surfaces, &contact, &sides, &court, &motion),
                Some(winner)
            );
            assert_eq!(
                uncertain_floor_no_crossing_winner(
                    &surfaces,
                    &[(0, Some(id), "dig"), (15, None, "unknown_touch")],
                    &sides,
                    &court,
                    &motion
                ),
                None
            );
            assert_eq!(
                uncertain_floor_no_crossing_winner(
                    &surfaces,
                    &contact,
                    &BTreeMap::new(),
                    &court,
                    &motion
                ),
                None
            );
            surfaces[0].outcome = "out";
            assert_eq!(
                uncertain_floor_no_crossing_winner(&surfaces, &contact, &sides, &court, &motion),
                None
            );
        }
    }

    use super::*;

    #[test]
    fn score_rechecks_near_net_only_with_verified_ball_center() {
        use sha2::{Digest, Sha256};
        let court = CourtTransform::new([[0.1, 1.05], [0.38, 0.34], [0.62, 0.34], [0.9, 1.05]])
            .unwrap()
            .with_net(Some([[0.28, 0.325], [0.72, 0.325]]))
            .unwrap();
        let [x, y] = court.floor_to_image([0.04, -4.3]).unwrap();
        let root = std::env::temp_dir().join(format!("volley-score-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let row = |index, ball| json!({"frame_index":index,"selected_ball":ball});
        let ball = |index, cx: f64, cy: f64| {
            json!({"source_model":"vballnet","detection":{
            "frame_index":index,"class_name":"ball","score":0.8,
            "bbox_xyxy_norm":[cx-0.007,cy-0.01,cx+0.007,cy+0.01]}})
        };
        let data = format!(
            "{}\n{}\n{}\n",
            row(0, ball(0, x, y)),
            row(1, Value::Null),
            row(2, ball(2, 0.8, 0.8))
        );
        std::fs::write(&path, &data).unwrap();
        let sha = format!("{:x}", Sha256::digest(data.as_bytes()));
        let source = Some((path.as_path(), sha.as_str(), 3));
        for (frame, expected) in [
            (0, "near_half"),
            (1, "line_uncertain"),
            (2, "line_uncertain"),
        ] {
            assert_eq!(
                score_landing("line_uncertain", Some([x, y]), Some(&court), frame, source).unwrap(),
                expected
            );
        }
        let mut saved = json!({"winning_team":null,"touches":[],"team_1":[],"team_2":[]});
        refresh_floor_winner(
            &mut saved,
            score_landing("line_uncertain", Some([x, y]), Some(&court), 0, source).unwrap(),
        );
        assert_eq!(saved["winning_team"], "team_2");
        assert_eq!(saved["touches"], json!([]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn in_court_point_does_not_depend_on_identified_players() {
        let sides = BTreeMap::from([(1, CourtSide::Near)]);
        let mut saved = build(0, 40, &sides, &[1], &[], Some((25, "near_half")), 0.0);
        assert_eq!(saved["winning_team"], "team_2");
        assert_eq!(saved["team_2"], json!([]));
        saved["winning_team"] = Value::Null;
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        refresh_floor_winner(&mut saved, scoring_landing("near_half", None, Some(&court)));
        assert_eq!(saved["winning_team"], "team_2");
        let out = build(
            0,
            40,
            &sides,
            &[1],
            &[(20, Some(1), "serve")],
            Some((25, "out")),
            0.0,
        );
        assert_eq!(out["winning_team"], "team_2");
    }

    #[test]
    fn initial_serve_source_is_scoped_and_unassigned_is_not_guessed() {
        let proposal = |start, at, id| {
            json!({
                "rally_start_frame":start,"trajectory_start_frame":at,
                "provisional_track_id":id,"kind":"serve",
                "source":"rally_trajectory_start_v1","identity_verified":false
            })
        };
        let data = json!({"initial_serve_proposals":[
            proposal(10, 15, Some(1)), proposal(50, 52, None)
        ]});
        let manifest = json!({"initial_serve_proposal_count":2});
        let ranges = [(10, 40), (50, 80)];
        assert_eq!(
            parse_initial_serves(&data, &manifest, &ranges).unwrap(),
            BTreeMap::from([(10, (15, Some(1))), (50, (52, None))])
        );

        let mut invalid = data.clone();
        invalid["initial_serve_proposals"][1]["rally_start_frame"] = json!(10);
        assert!(parse_initial_serves(&invalid, &manifest, &ranges).is_err());
        invalid = data.clone();
        invalid["initial_serve_proposals"][0]["trajectory_start_frame"] = json!(50);
        assert!(parse_initial_serves(&invalid, &manifest, &ranges).is_err());
    }

    #[test]
    fn initial_serve_is_saved_once_even_without_roster_assignment() {
        let mut saved = json!({"touches":[{"track_id":2,"kind":"dig","time_sec":3.0}]});
        include_initial_serve(
            &mut saved,
            &[1, 2],
            (10, 100),
            Some(80),
            2.0,
            Some((15, Some(1))),
        );
        assert_eq!(
            saved["touches"],
            json!([
                {"track_id":1,"kind":"serve","time_sec":2.5},
                {"track_id":2,"kind":"dig","time_sec":3.0}
            ])
        );
        let expected = saved.clone();
        include_initial_serve(
            &mut saved,
            &[1, 2],
            (10, 100),
            Some(80),
            2.0,
            Some((15, Some(1))),
        );
        assert_eq!(saved, expected);
        let mut other = json!({"touches":[]});
        include_initial_serve(
            &mut other,
            &[1, 2],
            (10, 100),
            Some(80),
            2.0,
            Some((15, Some(7))),
        );
        include_initial_serve(
            &mut other,
            &[1, 2],
            (10, 100),
            Some(12),
            2.0,
            Some((15, Some(1))),
        );
        assert_eq!(
            other["touches"],
            json!([{"track_id":null,"kind":"serve","time_sec":2.5}])
        );
    }

    #[test]
    fn saved_line_score_uses_geometry_without_changing_roster_or_touches() {
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let sides = BTreeMap::from([(1, CourtSide::Near), (2, CourtSide::Far)]);
        let mut saved = build(
            0,
            40,
            &sides,
            &[1, 2],
            &[(20, Some(1), "attack")],
            Some((25, "line_uncertain")),
            0.0,
        );
        let touches = saved["touches"].clone();
        for (x, expected) in [(-3.0, "team_2"), (3.0, "team_1")] {
            refresh_floor_winner(
                &mut saved,
                scoring_landing(
                    "line_uncertain",
                    court.floor_to_image([x, -4.5]),
                    Some(&court),
                ),
            );
            assert_eq!(saved["winning_team"], expected);
            assert_eq!(saved["touches"], touches);
        }
        refresh_floor_winner(
            &mut saved,
            scoring_landing("line_uncertain", None, Some(&court)),
        );
        assert!(saved["winning_team"].is_null());
    }

    #[test]
    fn completed_rally_without_floor_awards_opponent_of_last_touch() {
        let sides = BTreeMap::from([(20, CourtSide::Near), (25, CourtSide::Far)]);
        let roster = [20, 25, 30];
        let score = |observed: &[(u64, Option<u64>, &str)], floor| {
            build(1050, 1412, &sides, &roster, observed, floor, 0.0)["winning_team"].clone()
        };
        let observed = [(1320, Some(20), "attack"), (1369, Some(25), "dig")];
        assert_eq!(score(&observed, None), "team_1");
        assert_eq!(score(&observed[..1], None), "team_2");
        assert_eq!(score(&observed, Some((1400, "near_half"))), "team_2");
        assert_eq!(
            score(&observed, Some((1400, "line_uncertain"))),
            Value::Null
        );
        assert_eq!(score(&[], None), Value::Null);
        let unassigned = [
            (1369, Some(25), "unknown_touch"),
            (1400, None, "unknown_touch"),
            (1408, None, "unknown_touch"),
        ];
        assert_eq!(score(&unassigned, None), "team_1");
        assert_eq!(score(&unassigned, Some((1410, "out"))), "team_1");
        assert_eq!(score(&unassigned[1..], None), Value::Null);
        assert_eq!(score(&unassigned, Some((1410, "near_half"))), "team_2");
        assert_eq!(
            score(
                &[(1369, Some(25), "dig"), (1400, None, "unknown_touch")],
                None
            ),
            "team_1"
        );
        assert_eq!(
            score(
                &[(1369, Some(25), "dig"), (1400, Some(30), "unknown_touch")],
                None
            ),
            Value::Null
        );
    }
    #[test]
    fn accepted_touch_frames_survive_unknown_players_and_types() {
        let contacts = [
            (110, None, "unknown_touch"),
            (111, Some(3), "unknown_touch"),
            (112, Some(3), "dig"),
        ];
        let saved = build(80, 234, &BTreeMap::new(), &[3], &contacts, None, 0.0);
        assert_eq!(
            saved["touches"],
            json!([
                {"track_id":null,"kind":"unknown_touch","time_sec":110.0/30.0},
                {"track_id":3,"kind":"unknown_touch","time_sec":111.0/30.0},
                {"track_id":3,"kind":"dig","time_sec":112.0/30.0}
            ])
        );
    }

    #[test]
    fn first_floor_limits_scoring_without_removing_detector_contacts() {
        let sides = BTreeMap::from([
            (1, CourtSide::Near),
            (2, CourtSide::Far),
            (9, CourtSide::Far),
        ]);
        let observed = [
            (10, Some(1), "serve"),
            (20, Some(2), "attack"),
            (30, Some(1), "dig"),
        ];
        let result = build(0, 40, &sides, &[1, 2, 3], &observed, Some((25, "out")), 2.0);
        assert_eq!(result["team_1"], json!([1]));
        assert_eq!(result["team_2"], json!([2]));
        assert_eq!(result["winning_team"], "team_1");
        assert_eq!(result["touches"].as_array().unwrap().len(), 3);
        assert_eq!(result["touches"][2]["kind"], "dig");
        assert_eq!(result["touches"][0]["kind"], "serve");
        assert_eq!(result["touches"][0]["time_sec"], json!(2.0 + 10.0 / 30.0));
        let unknown = build(
            0,
            40,
            &sides,
            &[1, 2],
            &[(20, None, "unknown_touch")],
            Some((25, "out")),
            0.0,
        );
        assert!(unknown["winning_team"].is_null());
    }
}
