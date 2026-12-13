use super::*;

fn strong_occluded_launch(event: &PhysicalTouchCandidate) -> bool {
    event.physical_motion_supported
        && event.provisional_track_id.is_some()
        && event.ball_occluded_at_contact
        && event.inferred_body_reach_supported
        && !event.body_contact_supported
        && event.contact_landmark.is_none()
        && event.motion_frame_index == event.frame_index
        && event.probability.is_finite()
        && event.probability >= 0.65
        && event.speed_before_px_frame.is_finite()
        && (0.0..3.0).contains(&event.speed_before_px_frame)
        && event.speed_after_px_frame.is_finite()
        && (14.0..=60.0).contains(&event.speed_after_px_frame)
        && event.velocity_residual_px_frame.is_finite()
        && event.velocity_residual_px_frame >= 14.0
}

pub(super) fn retain_refined_pose_candidates(
    events: &mut Vec<PhysicalTouchCandidate>,
    supported: &[bool],
) {
    let mut flags = supported.iter().copied();
    events.retain(|event| flags.next().unwrap_or(false) || strong_occluded_launch(event));
}

#[cfg(test)]
pub(super) fn retain_pose_confirmed_events(events: &mut Vec<PhysicalTouchCandidate>) {
    events.retain(|event| {
        event.physical_motion_supported
            && event.provisional_track_id.is_some()
            && (event.body_contact_supported && event.contact_landmark.is_some()
                || strong_occluded_launch(event))
    });
}

fn is_launch_departure_echo(
    launch: &PhysicalTouchCandidate,
    departure: &PhysicalTouchCandidate,
    separation: u64,
) -> bool {
    let elapsed = departure.frame_index.saturating_sub(launch.frame_index);
    strong_occluded_launch(launch)
        && departure.frame_index >= launch.frame_index
        && (1..=separation).contains(&elapsed)
        && departure.physical_motion_supported
        && departure.direction_change_deg.is_finite()
        && departure.direction_change_deg < 25.0
        && departure.speed_before_px_frame.is_finite()
        && departure.speed_after_px_frame.is_finite()
        && departure.speed_after_px_frame > departure.speed_before_px_frame + 8.0
        && departure.speed_before_px_frame <= launch.speed_after_px_frame
        && departure.ball_x_px.is_finite()
        && departure.ball_y_px.is_finite()
        && (departure.ball_x_px - launch.ball_x_px).hypot(departure.ball_y_px - launch.ball_y_px)
            <= 16.0 + launch.speed_after_px_frame * elapsed as f64 * 1.45
}

pub(super) fn separate_ground_contacts(
    events: &mut Vec<PhysicalTouchCandidate>,
    ground: &mut Vec<volley_core::motion::GroundContact>,
) {
    ground.retain(|contact| {
        !events.iter().any(|event| {
            event.frame_index == contact.frame
                && event.body_contact_supported
                && event.contact_landmark.is_some()
                && event.provisional_track_id.is_some()
        })
    });
    events.retain(|event| {
        !ground.iter().any(|contact| {
            contact.frame == event.frame_index
                || (event.frame_index < contact.frame
                    && contact.frame - event.frame_index <= 3
                    && !event.body_contact_supported
                    && event.contact_landmark.is_none()
                    && !event.inferred_body_reach_supported)
                || (event.frame_index < contact.frame
                    && contact.frame - event.frame_index <= 10
                    && event.ball_occluded_at_contact
                    && event.provisional_track_id.is_none()
                    && !event.body_contact_supported)
                || (event.frame_index > contact.frame
                    && event.frame_index - contact.frame <= 10
                    && !event.body_contact_supported)
        })
    });
}

pub(super) fn source_frame_contains_track(
    frames: &[TouchFrame],
    frame_index: u64,
    track_id: u64,
) -> bool {
    let Some(first) = frames.first() else {
        return false;
    };
    frame_index
        .checked_sub(first.frame_index)
        .and_then(|offset| usize::try_from(offset).ok())
        .and_then(|offset| frames.get(offset))
        .is_some_and(|frame| {
            frame.frame_index == frame_index
                && frame
                    .players
                    .iter()
                    .any(|player| player.track_id == track_id)
        })
}

pub(super) fn previous_touch_side(
    previous: Option<(u64, Option<volley_core::court_geometry::CourtSide>)>,
    current: u64,
    windows: &[(u64, u64)],
    rally_starts: &[u64],
    ground_contacts: &[volley_core::motion::GroundContact],
) -> Option<volley_core::court_geometry::CourtSide> {
    previous.and_then(|(frame, side)| {
        let between = |boundary: u64| frame < boundary && boundary <= current;
        (frame < current
            && windows
                .iter()
                .any(|&(first, last)| first <= frame && current <= last)
            && !rally_starts.iter().copied().any(between)
            && !ground_contacts.iter().any(|ground| between(ground.frame)))
        .then_some(side)
        .flatten()
    })
}

#[cfg(test)]
#[test]
fn block_context_never_crosses_rally_or_ground_boundaries() {
    use volley_core::{court_geometry::CourtSide, motion::GroundContact};
    let prior = Some((10, Some(CourtSide::Near)));
    let windows = [(0, 40)];
    assert_eq!(
        previous_touch_side(prior, 30, &windows, &[0], &[]),
        Some(CourtSide::Near)
    );
    assert_eq!(
        previous_touch_side(prior, 30, &[(0, 20), (25, 40)], &[], &[]),
        None
    );
    assert_eq!(previous_touch_side(prior, 30, &windows, &[20], &[]), None);
    let ground = GroundContact {
        frame: 20,
        position: [0.5, 0.5],
        landing: "out".into(),
    };
    assert_eq!(
        previous_touch_side(prior, 30, &windows, &[], &[ground]),
        None
    );
    assert_eq!(
        previous_touch_side(Some((10, None)), 30, &windows, &[], &[]),
        None
    );
}

#[expect(clippy::too_many_arguments)]
pub(super) fn emit_contextual_touch(
    writer: &mut BufWriter<std::fs::File>,
    hash: &mut Sha256,
    mut event: PhysicalTouchCandidate,
    previous: &mut Option<(u64, Option<volley_core::court_geometry::CourtSide>)>,
    windows: &[(u64, u64)],
    rally_starts: &[u64],
    ground_contacts: &[volley_core::motion::GroundContact],
    court: Option<&CourtTransform>,
    net: Option<[[f64; 2]; 2]>,
    dimensions: (u32, u32),
) -> Result<bool, String> {
    let prior_side = previous_touch_side(
        *previous,
        event.frame_index,
        windows,
        rally_starts,
        ground_contacts,
    );
    let ball_point = [
        event.ball_x_px / f64::from(dimensions.0),
        event.ball_y_px / f64::from(dimensions.1),
    ];
    let net_contact = court.is_some_and(|c| c.supports_net_contact(ball_point))
        && volley_core::court_geometry::observed_net_contact(net, ball_point);
    court_touch::reconcile_block_origin(&mut event, prior_side, net_contact);
    *previous = Some((event.frame_index, event.court.map(|c| c.side)));
    emit_record(writer, hash, &event)?;
    Ok(event.action_prediction.is_some())
}

fn emit_record(
    writer: &mut BufWriter<std::fs::File>,
    hash: &mut Sha256,
    event: &PhysicalTouchCandidate,
) -> Result<(), String> {
    let mut bytes =
        serde_json::to_vec(event).map_err(|e| format!("Serialize motion-backed touch: {e}"))?;
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .map_err(|e| format!("Write CPU touch: {e}"))?;
    hash.update(&bytes);
    Ok(())
}

#[cfg(test)]
pub(super) fn select_pending_touch(
    pending: &mut Option<PhysicalTouchCandidate>,
    event: PhysicalTouchCandidate,
    separation: u64,
) -> Option<PhysicalTouchCandidate> {
    select_pending_touch_by(pending, event, separation, |event| event)
}

pub(super) fn select_pending_touch_by<T>(
    pending: &mut Option<T>,
    event: T,
    separation: u64,
    evidence: impl Fn(&T) -> &PhysicalTouchCandidate,
) -> Option<T> {
    let candidate = evidence(&event);
    if let Some(previous) = pending.as_ref() {
        let last = evidence(previous);
        if candidate.is_motion_echo_of(last) {
            return None;
        }
        if last.is_motion_echo_of(candidate) {
            *pending = Some(event);
            return None;
        }
        if is_launch_departure_echo(last, candidate, separation) {
            return None;
        }
        let same_serve = candidate.provisional_track_id.is_some()
            && candidate.provisional_track_id == last.provisional_track_id
            && [candidate, last].iter().all(|candidate| {
                candidate
                    .action_prediction
                    .as_ref()
                    .is_some_and(|p| p.kind == volley_core::action_prediction::ActionKind::Serve)
            })
            && candidate.frame_index.saturating_sub(last.frame_index)
                <= 2 * (INITIAL_SERVE_CONTACT_FRAMES - 1);
        if same_serve || candidate.frame_index.saturating_sub(last.frame_index) <= separation {
            let better = match (candidate.contact_landmark, last.contact_landmark) {
                (Some(next), Some(previous))
                    if candidate.body_contact_supported && last.body_contact_supported =>
                {
                    next.priority_distance() < previous.priority_distance()
                        || (next.priority_distance() == previous.priority_distance()
                            && candidate.probability > last.probability)
                }
                _ => {
                    (candidate.body_contact_supported, candidate.probability)
                        > (last.body_contact_supported, last.probability)
                }
            };
            if better {
                *pending = Some(event);
            }
            return None;
        }
    }
    pending.replace(event)
}
