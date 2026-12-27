use super::*;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct InitialServeProposal {
    pub(super) rally_start_frame: u64,
    pub(super) trajectory_start_frame: Option<u64>,
    #[serde(skip)]
    pub(super) first_crossing_frame: Option<u64>,
    #[serde(skip)]
    pub(super) projected_from: Option<CourtSide>,
    pub(super) provisional_track_id: Option<u64>,
    pub(super) kind: &'static str,
    pub(super) identity_verified: bool,
    pub(super) source: &'static str,
}

pub(crate) const INITIAL_SERVE_ATTRIBUTION_VERSION: &str = "serve_strike_position_v25";
pub(crate) const INITIAL_SERVE_SEARCH_FRAMES: u64 = 50;
pub(crate) const INITIAL_SERVE_FLIGHT_FRAMES: u64 = 120;
pub(crate) const INITIAL_SERVE_CONTACT_FRAMES: u64 = 5;

pub(super) fn unique_post_serve_entry(
    frames: &[TouchFrame],
    rally_start: u64,
    launch_frame: u64,
    matches_origin: impl Fn(u64) -> bool,
    allow_interior_entry: bool,
) -> Option<u64> {
    let mut tracks = BTreeMap::<u64, Vec<(u64, [f64; 4])>>::new();
    for frame in frames.iter().filter(|frame| {
        frame.frame_index >= rally_start
            && (allow_interior_entry || frame.frame_index < launch_frame.saturating_add(90))
    }) {
        for player in &frame.players {
            tracks
                .entry(player.track_id)
                .or_default()
                .push((frame.frame_index, player.bbox_xyxy_norm));
        }
    }
    let mut candidates = tracks.into_iter().filter_map(|(id, samples)| {
        if !matches_origin(id) {
            return None;
        }
        let first_visible = samples.first()?.0;
        let &(first_frame, first) = samples.iter().find(|(frame, _)| *frame >= launch_frame)?;
        let new_entry = first_visible > launch_frame;
        let edge = first[0] <= 0.02 || first[2] >= 0.98 || first[1] <= 0.02 || first[3] >= 0.98;
        if !edge && !(new_entry && allow_interior_entry) {
            return None;
        }
        let observations = samples
            .iter()
            .filter(|(at, _)| *at >= first_frame && *at <= first_frame + 30)
            .count();
        ((edge || (allow_interior_entry && new_entry)) && observations >= 3)
            .then_some((id, first_frame))
    });
    let (id, _) = candidates.next()?;
    candidates.next().is_none().then_some(id)
}
#[cfg(test)]
pub(super) fn calibrated_serve_origin(
    frames: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
) -> Option<(u64, CourtSide)> {
    calibrated_serve_flight(frames, rally_start, court, min_score)
        .map(|(launch, side, _)| (launch, side))
}

fn calibrated_serve_flight(
    frames: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
) -> Option<(u64, CourtSide, u64)> {
    use volley_core::{
        ball_interpolation::StabilizedBallMotion,
        rally_reconstruction::serve_flight::ServeFlightDetector,
    };
    let end = frames.last()?.frame_index.checked_sub(rally_start)?;
    if end >= INITIAL_SERVE_FLIGHT_FRAMES {
        return None;
    }
    let mut points = vec![None; end as usize + 1];
    let mut interpolated = vec![false; points.len()];
    let mut observed = 0;
    for frame in frames {
        let index = frame.frame_index.checked_sub(rally_start)? as usize;
        let Some(ball) = frame.selected_ball.as_ref() else {
            continue;
        };
        let synthetic = ball.source_model == volley_core::touch_pipeline::INTERPOLATED_BALL_SOURCE;
        if !ball.passes_ball_score(min_score) {
            continue;
        }
        let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
        points[index] = Some([(x1 + x2) * 0.5, (y1 + y2) * 0.5]);
        interpolated[index] = synthetic;
        observed += usize::from(!synthetic);
    }
    let motion = StabilizedBallMotion {
        points,
        interpolated,
        rejected_frames: Vec::new(),
        flight_refined_frames: Vec::new(),
        confidence_frames: observed,
        observed_frames: observed,
    };
    let (launch, side, crossing) =
        ServeFlightDetector::new(court)?.opening_flight(&motion, (0, end), 0)?;
    Some((rally_start + launch, side, rally_start + crossing))
}

pub(super) fn serve_attribution_origin(
    frames: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
    flight: Option<(u64, CourtSide, u64)>,
) -> Option<(u64, CourtSide, Option<u64>)> {
    let flight_origin = flight.map(|(launch, side, crossing)| (launch, side, Some(crossing)));
    let mut depths = frames
        .iter()
        .filter(|frame| {
            (rally_start..rally_start.saturating_add(INITIAL_SERVE_SEARCH_FRAMES))
                .contains(&frame.frame_index)
        })
        .filter_map(|frame| {
            let ball = frame
                .selected_ball
                .as_ref()
                .filter(|ball| ball.passes_ball_score(min_score))?;
            let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
            let [depth, _] = court.to_court([(x1 + x2) * 0.5, (y1 + y2) * 0.5])?;
            Some((frame.frame_index, depth))
        });
    let Some((first_frame, first_depth)) = depths.next() else {
        return flight_origin;
    };
    if flight.is_some_and(|(launch, _, _)| {
        launch <= first_frame.saturating_add(INITIAL_SERVE_CONTACT_FRAMES)
    }) {
        return flight_origin;
    }
    let limit = flight.map_or(
        first_frame.saturating_add(INITIAL_SERVE_CONTACT_FRAMES),
        |(launch, _, _)| launch,
    );
    let initial_side = if first_depth < 0.0 {
        CourtSide::Near
    } else {
        CourtSide::Far
    };
    let mut last_depth = first_depth;
    for (frame, depth) in depths.take_while(|(frame, _)| *frame <= limit) {
        last_depth = depth;
        if first_depth * depth < 0.0 {
            return Some((first_frame, initial_side, Some(frame)));
        }
    }
    if flight_origin.is_some() {
        return flight_origin;
    }
    let delta = last_depth - first_depth;
    (delta.abs() > volley_core::court_geometry::SERVE_ZONE_MARGIN_M).then_some((
        first_frame,
        if delta > 0.0 {
            CourtSide::Near
        } else {
            CourtSide::Far
        },
        None,
    ))
}
/// Recheck the missing reception only when the fitted flight is a return
/// following the observed incoming flight. Evaluate the same motion detector
/// in reference-resolution coordinates so quantized 4K samples do not fail
/// its pixel tolerance. Keep the original frame and coordinates on output.
pub(super) fn serve_track_on_origin_side(
    frames: &[TouchFrame],
    id: u64,
    court: &CourtTransform,
    side: CourtSide,
) -> bool {
    let mut votes = TeamSideVotes::default();
    for player in frames
        .iter()
        .flat_map(|frame| &frame.players)
        .filter(|p| p.track_id == id)
    {
        votes.observe(court, player.bbox_xyxy_norm);
    }
    votes.side() == Some(side)
}

fn serve_zone_tracks(
    frames: &[TouchFrame],
    rally_start: u64,
    launch: u64,
    court: &CourtTransform,
    side: CourtSide,
) -> Vec<u64> {
    let mut depths = BTreeMap::<u64, Vec<f64>>::new();
    for frame in frames.iter().filter(|frame| {
        (rally_start..launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES))
            .contains(&frame.frame_index)
    }) {
        for player in &frame.players {
            if player.score > 0.0
                && player
                    .bbox_xyxy_norm
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                && player.bbox_xyxy_norm[0] < player.bbox_xyxy_norm[2]
                && player.bbox_xyxy_norm[1] < player.bbox_xyxy_norm[3]
            {
                if let Some(evidence) = court
                    .player_evidence(player.bbox_xyxy_norm)
                    .filter(|e| e.side == side && e.in_serve_zone)
                {
                    depths
                        .entry(player.track_id)
                        .or_default()
                        .push(evidence.x_m);
                }
            }
        }
    }
    let mut candidates = depths
        .into_iter()
        .filter_map(|(id, mut x)| {
            if !serve_track_on_origin_side(frames, id, court, side) {
                return None;
            }
            x.sort_by(f64::total_cmp);
            let middle = x.len() / 2;
            let median = if x.len() % 2 == 0 {
                (x[middle - 1] + x[middle]) * 0.5
            } else {
                x[middle]
            };
            Some((id, median.abs(), x.len()))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    candidates.into_iter().map(|(id, _, _)| id).collect()
}

pub(super) fn visible_launch_players(
    frames: &[TouchFrame],
    launch: u64,
    min_score: f64,
    matches_origin: impl Fn(u64) -> bool,
) -> Vec<(u64, f64)> {
    let mut candidates = BTreeMap::<u64, f64>::new();
    for frame in frames.iter().filter(|frame| {
        (launch.saturating_sub(8)..launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES))
            .contains(&frame.frame_index)
    }) {
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|ball| ball.passes_ball_score(min_score))
        else {
            continue;
        };
        let [a, b, c, d] = ball.bbox_xyxy_norm;
        let (x, y) = ((a + c) * 0.5, (b + d) * 0.5);
        for player in &frame.players {
            if !matches_origin(player.track_id) {
                continue;
            }
            let [x1, y1, x2, y2] = player.bbox_xyxy_norm;
            let (width, height) = (x2 - x1, y2 - y1);
            if width <= 0.0 || height <= 0.0 {
                continue;
            }
            let dx = (x - (x1 + x2) * 0.5).abs() / width;
            let dy = (y - (y1 + height * 0.20)).abs() / height;
            let clipped = x1 <= 0.02 || x2 >= 0.98 || y1 <= 0.02 || y2 >= 0.98;
            if frame.frame_index < launch && !clipped {
                continue;
            }
            let max_dy = if clipped { 1.0 } else { 0.70 };
            if dx <= 0.85 && dy <= max_dy {
                let score = dx.hypot(dy) + launch.saturating_sub(frame.frame_index) as f64 * 0.03;
                candidates
                    .entry(player.track_id)
                    .and_modify(|previous| *previous = previous.min(score))
                    .or_insert(score);
            }
        }
    }
    let mut ranked = candidates.into_iter().collect::<Vec<_>>();
    ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
    ranked
}

fn image_edges([x1, y1, x2, y2]: [f64; 4]) -> [bool; 4] {
    [x1 <= 0.02, y1 <= 0.02, x2 >= 0.98, y2 >= 0.98]
}

fn stable_edge_serve_entry(
    frames: &[TouchFrame],
    opening: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
) -> Option<(u64, CourtSide, u64)> {
    let samples = opening
        .iter()
        .filter(|frame| {
            (rally_start..rally_start.saturating_add(INITIAL_SERVE_SEARCH_FRAMES))
                .contains(&frame.frame_index)
        })
        .filter_map(|frame| {
            let ball = frame
                .selected_ball
                .as_ref()
                .filter(|b| b.passes_ball_score(min_score))?;
            let [a, b, c, d] = ball.bbox_xyxy_norm;
            let [depth, _] = court.to_court([(a + c) * 0.5, (b + d) * 0.5])?;
            Some((frame.frame_index, depth, image_edges(ball.bbox_xyxy_norm)))
        })
        .take(8)
        .collect::<Vec<_>>();
    let &(launch, _, edges) = samples.first()?;
    if samples.len() != 8
        || !edges.iter().any(|&edge| edge)
        || samples[7].0 > launch.saturating_add(10)
        || samples.windows(2).any(|pair| pair[1].0 - pair[0].0 > 2)
    {
        return None;
    }
    let delta = (samples[5..].iter().map(|sample| sample.1).sum::<f64>()
        - samples[..3].iter().map(|sample| sample.1).sum::<f64>())
        / 3.0;
    if delta.abs() <= volley_core::court_geometry::SERVE_ZONE_MARGIN_M
        || samples
            .windows(2)
            .filter(|pair| (pair[1].1 - pair[0].1) * delta > 0.0)
            .count()
            < 6
    {
        return None;
    }
    let side = if delta > 0.0 {
        CourtSide::Near
    } else {
        CourtSide::Far
    };
    let matches_entry = |id| {
        serve_track_on_origin_side(frames, id, court, side)
            && frames
                .iter()
                .filter(|frame| frame.frame_index >= rally_start)
                .find_map(|frame| {
                    frame
                        .players
                        .iter()
                        .find(|player| player.track_id == id)
                        .map(|player| (frame.frame_index, player.bbox_xyxy_norm))
                })
                .is_some_and(|(frame, bbox)| {
                    frame > launch
                        && image_edges(bbox)
                            .iter()
                            .zip(edges)
                            .any(|(&entry, origin)| entry && origin)
                })
    };
    let id = unique_post_serve_entry(frames, rally_start, launch, matches_entry, false)?;
    Some((launch, side, id))
}

fn back_line_entry(
    frames: &[TouchFrame],
    launch: u64,
    court: &CourtTransform,
) -> Option<(u64, CourtSide)> {
    use volley_core::court_geometry::{COURT_LENGTH_M, COURT_WIDTH_M, SERVE_ZONE_MARGIN_M};
    let mut tracks = BTreeMap::<u64, Vec<_>>::new();
    for frame in frames {
        for p in &frame.players {
            if p.score > 0.0 {
                if let Some(feet) = court.player_evidence(p.bbox_xyxy_norm) {
                    tracks
                        .entry(p.track_id)
                        .or_default()
                        .push((frame.frame_index, feet));
                }
            }
        }
    }
    let line = COURT_LENGTH_M / 2.0;
    let mut entries = tracks.into_iter().filter_map(|(id, samples)| {
        let &(first, feet) = samples.first()?;
        let late = first > launch;
        if !(feet.in_serve_zone || late && feet.x_m.abs() >= line - 1.2)
            || feet.y_m.abs() > COURT_WIDTH_M / 2.0 + SERVE_ZONE_MARGIN_M
            || !serve_track_on_origin_side(frames, id, court, feet.side)
        {
            return None;
        }
        (samples.len() >= 5).then_some((id, feet.side))
    });
    let entry = entries.next()?;
    entries.next().is_none().then_some(entry)
}

fn projected_serve_crossing(
    frames: &[TouchFrame],
    launch: u64,
    court: &CourtTransform,
    side: CourtSide,
) -> Option<u64> {
    let [a, b, _, _] = court.zones()?.net_surface?;
    let distance = |[x, y]: [f64; 2]| (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
    let direction =
        distance(court.floor_to_image([-4.5, 0.])?) - distance(court.floor_to_image([4.5, 0.])?);
    let sign = if side == CourtSide::Near {
        direction
    } else {
        -direction
    };
    if sign.abs() < 1e-5 {
        return None;
    }
    let mut from_server = false;
    let mut crossing = None;
    for frame in frames.iter().filter(|f| f.frame_index >= launch) {
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|b| b.is_trajectory_point())
        else {
            crossing = None;
            continue;
        };
        let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
        let d = distance([(x1 + x2) * 0.5, (y1 + y2) * 0.5]) * sign.signum();
        if d > 0.0 {
            from_server = true;
            crossing = None;
        } else if from_server {
            let at = *crossing.get_or_insert(frame.frame_index);
            if frame.frame_index >= at + 2 {
                return Some(at);
            }
        }
    }
    None
}

pub(super) fn likely_server_by_position(
    frames: &[TouchFrame],
    strike: u64,
    court: &CourtTransform,
    min_score: f64,
) -> Option<u64> {
    let side = serve_attribution_origin(frames, strike, court, min_score, None).map(|p| p.1);
    let mut tracks =
        BTreeMap::<u64, Vec<(u64, volley_core::court_geometry::CourtContactEvidence)>>::new();
    for frame in frames.iter().filter(|f| f.frame_index >= strike) {
        for player in &frame.players {
            if let Some(feet) = court.player_evidence(player.bbox_xyxy_norm) {
                tracks
                    .entry(player.track_id)
                    .or_default()
                    .push((frame.frame_index, feet));
            }
        }
    }
    let mut candidates = tracks.into_iter().filter_map(|(id, samples)| {
        let (_, first) = samples.first()?;
        (samples.len() >= 5 && first.in_serve_zone && side.is_none_or(|side| side == first.side))
            .then_some(id)
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}

fn first_serve_ball(
    frames: &[TouchFrame],
    start: u64,
    min_score: f64,
) -> Option<(u64, &TouchBall)> {
    frames
        .iter()
        .skip_while(|f| f.frame_index < start)
        .take_while(|f| f.frame_index < start.saturating_add(INITIAL_SERVE_SEARCH_FRAMES))
        .find_map(|frame| {
            frame
                .selected_ball
                .as_ref()
                .filter(|ball| ball.passes_ball_score(min_score))
                .map(|ball| (frame.frame_index, ball))
        })
}

fn outermost_serve_track(
    frames: &[TouchFrame],
    launch: u64,
    court: &CourtTransform,
    ball: &TouchBall,
) -> Option<(u64, CourtSide)> {
    use volley_core::court_geometry::COURT_LENGTH_M;
    let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
    let [depth, _] = court.to_court([(x1 + x2) * 0.5, (y1 + y2) * 0.5])?;
    let side = if depth < 0.0 {
        CourtSide::Near
    } else {
        CourtSide::Far
    };
    let mut depths = BTreeMap::<u64, Vec<f64>>::new();
    for frame in frames.iter().filter(|frame| {
        (launch.saturating_sub(8)..launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES))
            .contains(&frame.frame_index)
    }) {
        for player in &frame.players {
            if player.score > 0.0
                && player
                    .bbox_xyxy_norm
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                && player.bbox_xyxy_norm[0] < player.bbox_xyxy_norm[2]
                && player.bbox_xyxy_norm[1] < player.bbox_xyxy_norm[3]
            {
                if let Some(evidence) = court
                    .player_evidence(player.bbox_xyxy_norm)
                    .filter(|e| e.side == side)
                {
                    depths
                        .entry(player.track_id)
                        .or_default()
                        .push(evidence.x_m);
                }
            }
        }
    }
    let mut ranked = depths
        .into_iter()
        .filter_map(|(id, mut x)| {
            if x.len() < 3 || !serve_track_on_origin_side(frames, id, court, side) {
                return None;
            }
            x.sort_by(f64::total_cmp);
            let middle = x.len() / 2;
            let median = if x.len() % 2 == 0 {
                (x[middle - 1] + x[middle]) * 0.5
            } else {
                x[middle]
            };
            (median.abs() >= COURT_LENGTH_M / 2.0 - 1.2).then_some((id, median.abs()))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (id, best) = *ranked.first()?;
    (ranked.get(1).is_none_or(|(_, second)| best - second >= 0.5)).then_some((id, side))
}

pub(super) fn remaining_server(
    frames: &[TouchFrame],
    strike: u64,
    court: &CourtTransform,
) -> Option<u64> {
    let opening = &frames[..frames.partition_point(|f| f.frame_index <= strike)];
    let launch = opening
        .iter()
        .rev()
        .take_while(|f| f.selected_ball.is_some())
        .last()
        .or_else(|| frames.iter().find(|f| f.selected_ball.is_some()))?;
    let [x1, y1, x2, y2] = launch.selected_ball.as_ref()?.bbox_xyxy_norm;
    let [depth, _] = court.to_court([(x1 + x2) * 0.5, (y1 + y2) * 0.5])?;
    let side = if x1 <= 0.05 || x2 >= 0.95 {
        serve_attribution_origin(frames, launch.frame_index, court, 0.0, None).map(|p| p.1)
    } else {
        None
    }
    .unwrap_or(if depth < 0.0 {
        CourtSide::Near
    } else {
        CourtSide::Far
    });
    let mut tracks = BTreeMap::new();
    for frame in frames {
        for player in &frame.players {
            if player.score <= 0.0 {
                continue;
            }
            let Some(feet) = court.player_evidence(player.bbox_xyxy_norm) else {
                continue;
            };
            let (first, samples) = tracks
                .entry(player.track_id)
                .or_insert_with(|| (frame.frame_index, Vec::new()));
            if feet.side == side
                && frame.frame_index >= launch.frame_index.saturating_sub(4)
                && frame.frame_index <= launch.frame_index.max(*first).saturating_add(4)
            {
                samples.push(feet.x_m.abs());
            }
        }
    }
    tracks
        .into_iter()
        .filter_map(|(id, (first, mut depths))| {
            if depths.is_empty() {
                return None;
            }
            depths.sort_by(f64::total_cmp);
            Some((
                id,
                first > launch.frame_index && depths.len() >= 3,
                depths[depths.len() / 2],
            ))
        })
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)))
        .map(|p| p.0)
}

pub(super) fn detector_serve_proposal(
    frames: &[TouchFrame],
    window: (u64, u64),
    settings: TouchSettings,
    court: Option<&CourtTransform>,
) -> InitialServeProposal {
    let mut proposal = opening_serve_proposal(frames, window, settings, court);
    if proposal.provisional_track_id.is_none() {
        proposal.provisional_track_id =
            court.and_then(|court| remaining_server(frames, window.1, court));
    }
    proposal
}

pub(super) fn opening_serve_proposal(
    frames: &[TouchFrame],
    (start, strike): (u64, u64),
    settings: TouchSettings,
    court: Option<&CourtTransform>,
) -> InitialServeProposal {
    let flight = &frames[frames.partition_point(|f| f.frame_index < strike)..];
    let mut proposal = initial_serve_proposal(flight, strike, settings, court);
    proposal.rally_start_frame = start;
    proposal.trajectory_start_frame = Some(strike);
    let opening = &frames[..frames.partition_point(|f| f.frame_index <= strike)];
    let visible = |id| {
        opening
            .iter()
            .any(|f| f.players.iter().any(|p| p.track_id == id))
    };
    if let Some(court) = court.filter(|_| proposal.provisional_track_id.is_none_or(visible)) {
        let server = first_serve_ball(opening, start, settings.min_ball_score)
            .and_then(|(at, ball)| outermost_serve_track(frames, at, court, ball))
            .map(|(id, _)| id)
            .filter(|&id| visible(id));
        proposal.provisional_track_id = server.or(proposal.provisional_track_id);
    }
    if proposal.provisional_track_id.is_none() {
        if let Some(frame) = flight.first().filter(|frame| frame.frame_index == strike) {
            let at_strike = visible_launch_players(
                std::slice::from_ref(frame),
                strike,
                settings.min_ball_score,
                |_| true,
            );
            if let [(id, distance)] = at_strike.as_slice() {
                if *distance <= 0.6 {
                    proposal.provisional_track_id = Some(*id);
                    return proposal;
                }
            }
        }
        let side = court.and_then(|court| {
            serve_attribution_origin(flight, strike, court, settings.min_ball_score, None)
                .map(|p| p.1)
        });
        let near = visible_launch_players(frames, strike, settings.min_ball_score, |id| {
            court
                .zip(side)
                .is_none_or(|(court, side)| serve_track_on_origin_side(frames, id, court, side))
        });
        proposal.provisional_track_id = match near.as_slice() {
            [(id, _)] => Some(*id),
            [] => court.and_then(|court| {
                likely_server_by_position(frames, strike, court, settings.min_ball_score)
            }),
            _ => None,
        };
    }
    proposal
}

pub(crate) fn initial_serve_proposal(
    frames: &[TouchFrame],
    rally_start: u64,
    settings: TouchSettings,
    court: Option<&CourtTransform>,
) -> InitialServeProposal {
    let first_ball = first_serve_ball(frames, rally_start, settings.min_ball_score).map(|p| p.0);
    let opening = &frames[..frames.partition_point(|frame| {
        frame.frame_index < rally_start.saturating_add(INITIAL_SERVE_FLIGHT_FRAMES)
    })];
    let origin = court.and_then(|court| {
        calibrated_serve_flight(opening, rally_start, court, settings.min_ball_score)
    });
    // Keep launch, direction and crossing from the same opening flight.
    // A fitted return arc cannot supply the timing of an earlier incoming serve.
    let mut attribution = court.and_then(|court| {
        serve_attribution_origin(opening, rally_start, court, settings.min_ball_score, origin)
    });
    let mut launch = match court {
        Some(_) => attribution.map(|(frame, _, _)| frame),
        None => first_ball,
    };
    let mut candidate = if let Some(court) = court {
        attribution.and_then(|(first_motion, side, _)| {
            let matches_origin = |id| serve_track_on_origin_side(frames, id, court, side);
            let zone = serve_zone_tracks(frames, rally_start, first_motion, court, side);
            let visible =
                visible_launch_players(frames, first_motion, settings.min_ball_score, |id| {
                    zone.contains(&id)
                });
            visible
                .first()
                .map(|(id, _)| *id)
                .or_else(|| zone.first().copied())
                .or_else(|| {
                    unique_post_serve_entry(frames, rally_start, first_motion, matches_origin, true)
                })
        })
    } else {
        launch.and_then(|launch| {
            let nearby = visible_launch_players(frames, launch, settings.min_ball_score, |_| true);
            match nearby.as_slice() {
                [(id, _)] => Some(*id),
                [] => unique_post_serve_entry(frames, rally_start, launch, |_| true, false),
                _ => None,
            }
        })
    };
    if candidate.is_none() {
        if let Some((first_motion, side, id)) = court.and_then(|court| {
            stable_edge_serve_entry(frames, opening, rally_start, court, settings.min_ball_score)
        }) {
            let crossing = attribution
                .filter(|(frame, previous_side, _)| {
                    *frame == first_motion && *previous_side == side
                })
                .and_then(|(_, _, crossing)| crossing);
            attribution = Some((first_motion, side, crossing));
            launch = Some(first_motion);
            candidate = Some(id);
        }
    }
    let mut projected_from = None;
    if let Some(court) = court {
        if candidate.is_none() && origin.is_none() {
            if let Some(first) = first_ball {
                if let Some((id, side)) = back_line_entry(opening, first, court) {
                    candidate = Some(id);
                    launch = Some(first);
                    attribution = Some((first, side, None));
                }
            }
        }
        if candidate.is_none() {
            if let Some(at) = launch.or(first_ball) {
                if let Some((id, side)) = first_serve_ball(frames, at, settings.min_ball_score)
                    .and_then(|(_, ball)| outermost_serve_track(frames, at, court, ball))
                {
                    let crossing = attribution
                        .filter(|(frame, previous, _)| *frame == at && *previous == side)
                        .and_then(|(_, _, crossing)| crossing);
                    attribution = Some((at, side, crossing));
                    launch = Some(at);
                    candidate = Some(id);
                }
            }
        }
        if let Some((start, side, crossing)) = &mut attribution {
            if crossing.is_none() {
                *crossing = projected_serve_crossing(opening, *start, court, *side);
                projected_from = crossing.map(|_| *side);
            }
        }
    }
    InitialServeProposal {
        rally_start_frame: rally_start,
        trajectory_start_frame: launch.or_else(|| candidate.map(|_| rally_start)),
        first_crossing_frame: attribution.and_then(|(_, _, crossing)| crossing),
        projected_from,
        provisional_track_id: candidate,
        kind: "serve",
        identity_verified: false,
        source: "rally_trajectory_start_v1",
    }
}
pub(super) fn classify_opening_serve(
    event: &mut PhysicalTouchCandidate,
    proposal: &InitialServeProposal,
    frames: &[TouchFrame],
    dimensions: (u32, u32),
) {
    use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};

    let Some((launch, id)) = proposal
        .trajectory_start_frame
        .zip(proposal.provisional_track_id)
    else {
        return;
    };
    if event.provisional_track_id != Some(id)
        || event.frame_index < proposal.rally_start_frame
        || event.frame_index
            >= proposal
                .rally_start_frame
                .saturating_add(INITIAL_SERVE_SEARCH_FRAMES)
        || event.frame_index.abs_diff(launch) >= INITIAL_SERVE_CONTACT_FRAMES
        || !event.physical_motion_supported
        || !event.body_contact_supported
        || event.ball_occluded_at_contact
        || event.court.is_none()
        || event.speed_after_px_frame < 1.2 * event.speed_before_px_frame.max(0.1)
    {
        return;
    }
    let Some(contact) = event
        .contact_landmark
        .filter(|contact| contact.is_arm_contact())
    else {
        return;
    };
    let Some(player) = frames
        .iter()
        .find(|row| row.frame_index == event.frame_index)
        .and_then(|row| row.players.iter().find(|player| player.track_id == id))
    else {
        return;
    };
    let [x1, y1, x2, y2] = player.bbox_xyxy_norm;
    let height = (y2 - y1) * f64::from(dimensions.1);
    if height <= 0.0 {
        return;
    }
    let prediction = ActionPrediction {
        kind: ActionKind::Serve,
        method: PredictionMethod::CourtPoseMotionV1,
        evidence_score: (event.probability * (1.0 - contact.normalized_distance)).clamp(0.0, 1.0),
        depth_ratio: ((event.ball_y_px - y1 * f64::from(dimensions.1)) / height).clamp(-2.0, 3.0),
        posture_ratio: ((x2 - x1) * f64::from(dimensions.0) / height).clamp(0.0, 4.0),
    };
    if prediction.valid() {
        event.action_prediction = Some(prediction);
    }
}

impl InitialServeProposal {
    pub(super) fn observe_reception(&mut self, event: &PhysicalTouchCandidate) {
        if let Some((side, contact)) = self.projected_from.zip(event.court) {
            if contact.side != side
                && event.body_contact_supported
                && event.provisional_track_id.is_some()
                && self.trajectory_start_frame.is_some_and(|start| {
                    event.frame_index >= start.saturating_add(INITIAL_SERVE_CONTACT_FRAMES)
                })
                && self
                    .first_crossing_frame
                    .is_some_and(|end| event.frame_index < end)
            {
                self.first_crossing_frame = Some(event.frame_index);
            }
        }
    }
}

pub(super) fn retain_serve_sequence_event(
    event: &mut PhysicalTouchCandidate,
    proposal: &InitialServeProposal,
) -> bool {
    use volley_core::action_prediction::ActionKind;
    let is_serve = event
        .action_prediction
        .as_ref()
        .is_some_and(|p| p.kind == ActionKind::Serve);
    let at_launch = proposal
        .trajectory_start_frame
        .is_some_and(|launch| launch.abs_diff(event.frame_index) < INITIAL_SERVE_CONTACT_FRAMES);
    let matching_serve = is_serve
        && at_launch
        && proposal.provisional_track_id.is_some()
        && proposal.provisional_track_id == event.provisional_track_id;
    if proposal
        .first_crossing_frame
        .is_some_and(|crossing| event.frame_index < crossing)
        || at_launch
    {
        return matching_serve;
    }
    if is_serve && proposal.first_crossing_frame.is_some() {
        event.action_prediction = None;
    }
    true
}

pub(super) fn snap_initial_serve(
    proposals: &mut [InitialServeProposal],
    event: &PhysicalTouchCandidate,
) {
    use volley_core::action_prediction::ActionKind;
    if !event
        .action_prediction
        .as_ref()
        .is_some_and(|p| p.kind == ActionKind::Serve)
    {
        return;
    }
    let index = proposals.partition_point(|p| p.rally_start_frame <= event.frame_index);
    if let Some(proposal) = index.checked_sub(1).and_then(|i| proposals.get_mut(i)) {
        if proposal.provisional_track_id == event.provisional_track_id
            && proposal.trajectory_start_frame.is_some_and(|launch| {
                launch.abs_diff(event.frame_index) < INITIAL_SERVE_CONTACT_FRAMES
            })
            && event.frame_index
                < proposal
                    .rally_start_frame
                    .saturating_add(INITIAL_SERVE_SEARCH_FRAMES)
        {
            proposal.trajectory_start_frame = Some(event.frame_index);
        }
    }
}
