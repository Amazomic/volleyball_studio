use super::*;

/// Bounded 240-frame chunk, 40-frame halos for 5-frame smoothing, motion
/// window and time-cluster NMS. A single pending event deduplicates across
/// chunk seams. Source is hashed in the same pass. Whole matches never
/// require their frame records or raw player boxes to be resident in memory.
#[cfg(test)]
pub(crate) fn detect_stream(
    source: &Path,
    output: &Path,
    expected_sha: &str,
    count: u64,
    width: u32,
    height: u32,
    settings: TouchSettings,
) -> Result<(String, u64, u64), String> {
    detect_stream_with_pose(
        source,
        output,
        expected_sha,
        count,
        width,
        height,
        settings,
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
        None,
    )
}

#[cfg(test)]
pub(super) fn touch_confidence_passes(probability: f64, threshold: f64) -> bool {
    probability.is_finite() && probability >= threshold
}

pub(super) type TouchProgress<'a> = dyn FnMut(u64, u64, u64) -> Result<(), String> + 'a;

#[expect(clippy::too_many_arguments)]
pub(super) fn detect_stream_with_pose(
    source: &Path,
    output: &Path,
    expected_sha: &str,
    count: u64,
    width: u32,
    height: u32,
    settings: TouchSettings,
    interpolate_players: bool,
    pose_source: Option<(&Path, &str, bool)>,
    court: Option<&CourtTransform>,
    net: Option<[[f64; 2]; 2]>,
    training: &[training_samples::Example],
    ball_mask: Option<&crate::cpu_retrack::ball_track::BallTrackMask>,
    stabilized: Option<&StabilizedReplay>,
    ground_stage: Option<&ground_stage::PrimaryTouchDetection>,
    rally_starts: &[u64],
    preliminary_intervals: Option<&[(u64, u64)]>,
    mut on_progress: Option<&mut TouchProgress<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<(String, u64, u64), String> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err("cancelled".into());
    }
    settings.validate()?;
    if preliminary_intervals.is_some_and(|intervals| {
        intervals
            .iter()
            .any(|(start, end)| start > end || *end >= count)
            || intervals.windows(2).any(|pair| pair[0].1 >= pair[1].0)
    }) {
        return Err("Invalid preliminary rally intervals".into());
    }
    if count == 0 || count > 48 * 3600 * 30 {
        return Err("Touch source frame count exceeds limit".into());
    }
    let local_cancel = AtomicBool::new(false);
    let canonical_breaks = if ground_stage.is_none() {
        stabilized
            .map(|value| {
                trajectory_breaks(
                    &value.motion,
                    (width, height),
                    cancel.unwrap_or(&local_cancel),
                )
            })
            .transpose()?
    } else {
        None
    };
    let primary_breaks = ground_stage
        .map(|stage| stage.breaks.as_slice())
        .or(canonical_breaks.as_deref());
    let full_range = [(0, count - 1)];
    let windows = preliminary_intervals.unwrap_or(&full_range);
    let scoped_frames: u64 = windows.iter().map(|(start, end)| end - start + 1).sum();
    let mut reader = BoundedReader::open(source)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|e| format!("Create isolated touch output: {e}"))?;
    let mut writer = BufWriter::new(file);
    let mut output_hash = Sha256::new();
    let mut buffer: VecDeque<TouchFrame> = VecDeque::new();
    let mut refined = BTreeMap::<u64, Vec<PosePlayer>>::new();
    let mut hidden = BTreeMap::<u64, BTreeSet<u64>>::new();
    let mut occluded = OccludedTouchFrames::new();
    let mut next_emit = windows.first().map(|(start, _)| *start).unwrap_or(count);
    let mut window_index = 0;
    let mut completed_frames = 0;
    let mut emitted: u64 = 0;
    let classified = std::cell::Cell::new(0_u64);
    let mut motion_candidates: u64 = 0;
    let mut pending: Option<(PhysicalTouchCandidate, PhysicalTouchCandidate)> = None;
    let mut previous_touch = None;
    let mut emitted_touch_frames = Vec::new();
    let mut initial_serves = Vec::<InitialServeProposal>::new();
    let mut ground_contacts = Vec::<volley_core::motion::GroundContact>::new();
    let mut net_contacts = ground_stage
        .map(|stage| stage.net.clone())
        .unwrap_or_default();
    let separation = (settings.min_interval_sec * 30.0).round().max(1.0) as u64;
    let mut process_block = |start: u64,
                             end: u64,
                             input: &VecDeque<TouchFrame>,
                             refined: &BTreeMap<u64, Vec<PosePlayer>>,
                             hidden: &BTreeMap<u64, BTreeSet<u64>>,
                             occluded: &OccludedTouchFrames,
                             window: (u64, u64)|
     -> Result<(), String> {
        let region_start = start.saturating_sub(HALO as u64).max(window.0);
        let region_end = (end + HALO as u64).min(window.1 + 1);
        let first = input
            .front()
            .ok_or("Touch frame buffer is empty")?
            .frame_index;
        if region_start < first
            || region_end
                > input
                    .back()
                    .ok_or("Touch frame buffer truncated")?
                    .frame_index
                    + 1
        {
            return Err("Touch segment missing lookbehind or lookahead".into());
        }
        let offset = (region_start - first) as usize;
        let n = (region_end - region_start) as usize;
        let mut block = input
            .iter()
            .skip(offset)
            .take(n)
            .cloned()
            .collect::<Vec<_>>();
        // Consume the completed postprocessing Ball Stabilizer pass, if present.
        // Raw GPU/replay evidence remains immutable and SHA-verified.
        if let Some(stabilized) = stabilized {
            use_stabilized_ball(&mut block, &stabilized.motion);
        } else {
            gate_ball_confidence(&mut block, settings.min_ball_score);
        }
        let clean = if stabilized.is_some() {
            block
        } else if let Some(mask) = ball_mask {
            for frame in &mut block {
                if !mask.accepted[frame.frame_index as usize] {
                    frame.selected_ball = None;
                }
            }
            block
        } else {
            exclude_ball_teleports(&block, width, height)
        };
        if start == window.0 {
            let serve_frames = &clean[..clean.len().min(INITIAL_SERVE_FLIGHT_FRAMES as usize)];
            let poses = if let Some((root, fusion, interpolation)) = pose_source {
                pose_frames_policy(root, fusion, serve_frames, Some(interpolation), refined)?
            } else {
                refined
                    .range(window.0..window.0.saturating_add(INITIAL_SERVE_FLIGHT_FRAMES))
                    .map(|(&frame_index, players)| PoseFrame {
                        frame_index,
                        players: players.clone(),
                    })
                    .collect()
            };
            let strike = ground_stage
                .map(|stage| {
                    stage
                        .serves
                        .get(&window.0)
                        .copied()
                        .ok_or("Missing opening serve for confirmed rally")
                })
                .transpose()?;
            let propose = |frames: &[TouchFrame]| match strike {
                Some(at) => detector_serve_proposal(
                    frames,
                    &poses,
                    (window.0, at),
                    (width, height),
                    settings,
                    court,
                ),
                None => initial_serve_proposal(
                    frames,
                    &poses,
                    window.0,
                    (width, height),
                    settings,
                    court,
                ),
            };
            let mut proposal = propose(&clean);
            let mut extended = None;
            if court.is_some() && proposal.provisional_track_id.is_none() {
                let mut context = clean.clone();
                let next = context.last().map_or(window.0, |row| row.frame_index + 1);
                if next <= window.1 {
                    let mut samples = BTreeMap::<u64, usize>::new();
                    for player in context.iter().flat_map(|row| &row.players) {
                        *samples.entry(player.track_id).or_default() += 1;
                    }
                    crate::native_preview_overlay::for_each_verified_scoped_frame(
                        source,
                        expected_sha,
                        count,
                        &[(next, window.1)],
                        |row| {
                            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                                return Err("cancelled".into());
                            }
                            if let Some((frame, bytes)) = row {
                                let raw: TrackedFrame = serde_json::from_slice(bytes)
                                    .map_err(|e| format!("Invalid serve track source: {e}"))?;
                                let mut row = transform_frame(raw, frame)?;
                                row.selected_ball = None;
                                row.players.retain(|player| {
                                    let n = samples.entry(player.track_id).or_default();
                                    *n += 1;
                                    *n <= 30
                                });
                                if !row.players.is_empty() {
                                    context.push(row);
                                }
                            }
                            Ok(())
                        },
                    )?;
                    proposal = propose(&context);
                    extended = Some(context);
                }
            }
            if let Some(at) = strike {
                if proposal.provisional_track_id.is_none() {
                    proposal.provisional_track_id = court.and_then(|c| {
                        likely_server_by_position(
                            extended.as_deref().unwrap_or(&clean),
                            at,
                            c,
                            settings.min_ball_score,
                        )
                    });
                }
                classified.set(classified.get() + 1);
            }
            initial_serves.push(proposal);
        }
        // Reconstruct bounded positions of existing tracked skeletons only.
        // The immutable replay and original GPU player detections remain unchanged.
        let mut continuous = if interpolate_players {
            reconstruct_track_gaps(&clean)
        } else {
            clean
        };
        for frame in &mut continuous {
            if let Some(ids) = hidden.get(&frame.frame_index) {
                frame.players.retain(|p| !ids.contains(&p.track_id));
            }
        }
        let filtered = if let Some(calibration) = court {
            court_touch::filter_on_court(&continuous, calibration)
        } else {
            continuous
        };
        for range in volley_core::touch_pipeline::rally_frame_ranges(&filtered, rally_starts)? {
            let evidence_frames: &[TouchFrame] = &filtered[range];
            let start = start.max(evidence_frames[0].frame_index);
            let end = end.min(evidence_frames.last().unwrap().frame_index + 1);
            if start >= end {
                continue;
            }
            let mut possible_ground = ground_stage
                .map(|stage| {
                    let first = stage.contacts.partition_point(|c| c.frame < start);
                    let last = stage.contacts.partition_point(|c| c.frame < end);
                    stage.contacts[first..last].to_vec()
                })
                .unwrap_or_default();
            let impacts = primary_breaks.map(|events| {
                let first = events.partition_point(|event| event.frame < start as i64);
                let last = events.partition_point(|event| event.frame < end as i64);
                &events[first..last]
            });
            let mut events = if let Some(stage_impacts) = impacts.filter(|_| ground_stage.is_some())
            {
                stage_impacts
                    .iter()
                    .map(|impact| {
                        let row = &evidence_frames
                            [(impact.frame as u64 - evidence_frames[0].frame_index) as usize];
                        volley_core::touch_pipeline::trajectory_touch_candidate(
                            impact,
                            row.selected_ball.is_none(),
                        )
                    })
                    .collect()
            } else {
                detect_ball_trajectory_touches(
                    evidence_frames,
                    width,
                    height,
                    start,
                    end,
                    settings,
                    court.map(|court| (court, window.1)),
                    impacts,
                    &mut possible_ground,
                )?
            };
            if let (None, Some(stabilized), Some(court), Some(breaks)) =
                (ground_stage, stabilized, court, primary_breaks)
            {
                let first = breaks.partition_point(|event| event.frame < start as i64);
                let last = breaks.partition_point(|event| event.frame < end as i64);
                for impact in &breaks[first..last] {
                    if let Some(contact) = ground_stage::net_tape_contact(
                        &stabilized.motion,
                        impact,
                        court,
                        width,
                        height,
                    ) {
                        events.retain(|event| event.frame_index != contact.frame);
                        possible_ground.retain(|ground| ground.frame != contact.frame);
                        net_contacts.push(contact);
                    }
                }
            }
            let eligible_tracks = court
                .zip(
                    initial_serves
                        .last()
                        .filter(|serve| serve.rally_start_frame == window.0),
                )
                .and_then(|(court, serve)| {
                    Some((
                        court,
                        serve.trajectory_start_frame?,
                        serve.provisional_track_id?,
                    ))
                })
                .map(|(court, launch, server)| {
                    court_touch::pre_crossing_tracks(
                        &events,
                        evidence_frames,
                        court,
                        launch,
                        server,
                    )
                })
                .unwrap_or_default();
            attach_touch_source_evidence(
                &mut events,
                evidence_frames,
                width,
                height,
                settings.max_reach_ratio,
                |frame, track| {
                    eligible_tracks
                        .get(&frame)
                        .is_none_or(|ids| ids.contains(&track))
                },
            );
            if let Some((root, fusion, interpolation)) = pose_source {
                let mut classification_settings = settings;
                classification_settings.require_pose = false;
                refine_pose_events_policy(
                    &mut events,
                    evidence_frames,
                    (width, height),
                    root,
                    fusion,
                    classification_settings,
                    Some(interpolation),
                    refined,
                    &eligible_tracks,
                    court,
                )?;
            }
            resolve_overhead_occlusion(
                &mut events,
                evidence_frames,
                refined,
                occluded,
                (width, height),
                settings,
                &eligible_tracks,
            );
            resolve_nearest_occluded_track(
                &mut events,
                evidence_frames,
                refined,
                occluded,
                (width, height),
                settings,
                &eligible_tracks,
            );
            refine_motion_linked_overhead(
                &mut events,
                evidence_frames,
                refined,
                (width, height),
                settings,
            );
            apply_training(
                &mut events,
                evidence_frames,
                pose_source,
                width,
                height,
                settings,
                training,
                refined,
            )?;
            if let Some(intervals) = preliminary_intervals.filter(|_| ground_stage.is_none()) {
                events.retain(|event| {
                    intervals.iter().any(|(first, last)| {
                        event.frame_index >= *first && event.frame_index <= *last
                    })
                });
            }
            if let Some(calibration) = court {
                court_touch::annotate(&mut events, evidence_frames, calibration);
            }
            if net.is_some() {
                for event in &mut events {
                    if event.action_prediction.as_ref().is_some_and(|p| {
                        p.kind == volley_core::action_prediction::ActionKind::Block
                    }) && !volley_core::court_geometry::observed_net_contact(
                        net,
                        [
                            event.ball_x_px / width as f64,
                            event.ball_y_px / height as f64,
                        ],
                    ) {
                        event.action_prediction = None;
                    }
                }
            }

            for event in &mut events {
                if let Some(track_id) = event.provisional_track_id {
                    let (first_slice, second_slice) = input.as_slices();
                    if !source_frame_contains_track(first_slice, event.frame_index, track_id)
                        && !source_frame_contains_track(second_slice, event.frame_index, track_id)
                    {
                        event.provisional_track_id = None;
                        event.body_contact_supported = false;
                        event.contact_landmark = None;
                        event.contact_pose_sample_frame = None;
                        event.action_prediction = None;
                        event.court = None;
                    }
                }
            }
            if let (None, Some(stabilized), Some(court), Some(breaks)) =
                (ground_stage, stabilized, court, primary_breaks)
            {
                events.retain(|event| {
                    if event.provisional_track_id.is_some()
                        || event.body_contact_supported
                        || possible_ground
                            .iter()
                            .chain(&ground_contacts)
                            .any(|contact| contact.frame == event.frame_index)
                        || event.motion_frame_index != event.frame_index
                    {
                        return true;
                    }
                    let Ok(index) = breaks
                        .binary_search_by_key(&(event.frame_index as i64), |impact| impact.frame)
                    else {
                        return true;
                    };
                    let Some(contact) = ground_stage::net_contact(
                        &stabilized.motion,
                        &breaks[index],
                        court,
                        width,
                        height,
                    ) else {
                        return true;
                    };
                    net_contacts.push(contact);
                    false
                });
                if net_contacts.len() + ground_contacts.len() + possible_ground.len() > 30_000 {
                    return Err("Net contact count exceeds limit".into());
                }
            }
            if ground_stage.is_none() {
                separate_ground_contacts(&mut events, &mut possible_ground);
            }
            if let Some(calibration) = court {
                court_touch::attach_occluded_followups(
                    &mut events,
                    evidence_frames,
                    calibration,
                    (width, height),
                    pending.as_ref().map(|(detection, _)| detection),
                );
                for event in events
                    .iter_mut()
                    .filter(|e| e.inferred_body_reach_supported)
                {
                    let (first_slice, second_slice) = input.as_slices();
                    if event.provisional_track_id.is_some_and(|id| {
                        !source_frame_contains_track(first_slice, event.frame_index, id)
                            && !source_frame_contains_track(second_slice, event.frame_index, id)
                    }) {
                        event.provisional_track_id = None;
                        event.inferred_body_reach_supported = false;
                        event.action_prediction = None;
                        event.court = None;
                    }
                }
                if events
                    .iter()
                    .any(|e| e.inferred_body_reach_supported && e.action_prediction.is_some())
                {
                    if let Some((root, fusion, interpolation)) = pose_source {
                        let poses = pose_frames_policy(
                            root,
                            fusion,
                            evidence_frames,
                            Some(interpolation),
                            refined,
                        )?;
                        for event in events
                            .iter_mut()
                            .filter(|e| e.inferred_body_reach_supported)
                        {
                            let Some((id, geometry)) = event
                                .provisional_track_id
                                .zip(event.action_prediction.as_ref())
                            else {
                                continue;
                            };
                            let Some(player) = evidence_frames
                                .iter()
                                .find(|row| row.frame_index == event.frame_index)
                                .and_then(|row| row.players.iter().find(|p| p.track_id == id))
                            else {
                                continue;
                            };
                            let Some(pose) = poses
                                .iter()
                                .find(|row| row.frame_index == event.frame_index)
                                .and_then(|row| {
                                    row.players
                                        .iter()
                                        .find(|p| p.track_id == id && !p.interpolated)
                                })
                            else {
                                continue;
                            };
                            let evidence = volley_core::pose_classification::PoseEvidence {
                                keypoints: pose.keypoints,
                                ball_x_norm: event.ball_x_px / f64::from(width),
                                ball_y_norm: event.ball_y_px / f64::from(height),
                                video_width: f64::from(width),
                                video_height: f64::from(height),
                                player_bbox_norm: player.bbox_xyxy_norm,
                            };
                            if let Some(prediction) = refine_observed_pose_motion(
                                &poses,
                                event.frame_index,
                                id,
                                &evidence,
                                geometry,
                            ) {
                                event.action_prediction = Some(prediction);
                            }
                        }
                    }
                }
            }
            if ground_contacts.len() + possible_ground.len() + net_contacts.len() > 30_000 {
                return Err("Ground contact count exceeds limit".into());
            }
            let classification_poses = if events.is_empty() {
                Vec::new()
            } else if let Some((root, fusion, _)) = pose_source {
                if !refined.is_empty() || native_preview_pose::source_info(root, fusion)?.is_some()
                {
                    pose_frames_policy(root, fusion, evidence_frames, Some(false), refined)?
                } else {
                    Vec::new()
                }
            } else {
                refined
                    .range(
                        evidence_frames[0].frame_index
                            ..=evidence_frames.last().unwrap().frame_index,
                    )
                    .map(|(&frame_index, players)| PoseFrame {
                        frame_index,
                        players: players.clone(),
                    })
                    .collect()
            };
            ground_contacts.extend(possible_ground);
            for mut event in events {
                let at = event.frame_index;
                if settings.algorithm == TouchAlgorithm::BallTrajectory
                    && event.provisional_track_id.is_none()
                    && !ground_contacts
                        .iter()
                        .any(|contact| contact.frame.abs_diff(at) <= 10)
                    && !net_contacts
                        .iter()
                        .any(|contact| contact.frame.abs_diff(at) <= 3)
                {
                    let source_frame = at
                        .checked_sub(first)
                        .and_then(|offset| input.get(offset as usize));
                    if source_frame.is_some_and(|source| {
                        volley_core::touch_pipeline::attribute_unique_rebound_without_pose(
                            &mut event,
                            evidence_frames,
                            source,
                            refined.get(&at).map(Vec::as_slice).unwrap_or_default(),
                            (width, height),
                            settings,
                            eligible_tracks.get(&at).map(Vec::as_slice),
                        )
                    }) {
                        if let Some(calibration) = court {
                            court_touch::annotate(
                                std::slice::from_mut(&mut event),
                                evidence_frames,
                                calibration,
                            );
                        }
                    }
                }
                if let Some(proposal) = initial_serves.last_mut().filter(|p| {
                    ground_stage.is_none()
                        && preliminary_intervals.is_some()
                        && p.rally_start_frame == window.0
                }) {
                    classify_opening_serve(&mut event, proposal, evidence_frames, (width, height));
                    proposal.observe_reception(&event);
                    if !retain_serve_sequence_event(&mut event, proposal) {
                        continue;
                    }
                }
                let prior = pending
                    .as_ref()
                    .map(|(_, p)| (p.frame_index, p.court.map(|c| c.side)))
                    .or(previous_touch)
                    .filter(|(frame, _)| {
                        ground_stage.is_some()
                            || event.frame_index.saturating_sub(*frame) > separation
                    })
                    .and_then(|p| {
                        previous_touch_side(
                            Some(p),
                            event.frame_index,
                            windows,
                            rally_starts,
                            &ground_contacts,
                        )
                        .map(|side| (p.0, side))
                    });
                if let (Some(calibration), Some(poses), Some(row)) = (
                    court,
                    refined.get(&event.frame_index),
                    evidence_frames
                        .iter()
                        .find(|row| row.frame_index == event.frame_index),
                ) {
                    let side = prior.map(|(_, side)| side);
                    let (first_slice, second_slice) = input.as_slices();
                    let eligible_poses = poses
                        .iter()
                        .filter(|pose| {
                            (source_frame_contains_track(
                                first_slice,
                                event.frame_index,
                                pose.track_id,
                            ) || source_frame_contains_track(
                                second_slice,
                                event.frame_index,
                                pose.track_id,
                            )) && eligible_tracks
                                .get(&event.frame_index)
                                .is_none_or(|ids| ids.contains(&pose.track_id))
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    court_touch::prefer_teammate_underhand(
                        &mut event,
                        row,
                        &eligible_poses,
                        calibration,
                        side,
                        (width, height),
                        settings,
                    );
                }
                motion_candidates += 1;

                let mut resolved = if settings.algorithm == TouchAlgorithm::BallTrajectory
                    && (event.provisional_track_id.is_some()
                        || (!ground_contacts.iter().any(|c| c.frame.abs_diff(at) <= 10)
                            && !net_contacts.iter().any(|c| c.frame.abs_diff(at) <= 3)))
                {
                    let (first_slice, second_slice) = input.as_slices();
                    let eligible = evidence_frames
                        .iter()
                        .find(|f| f.frame_index == at)
                        .into_iter()
                        .flat_map(|f| &f.players)
                        .filter(|p| {
                            (source_frame_contains_track(first_slice, at, p.track_id)
                                || source_frame_contains_track(second_slice, at, p.track_id))
                                && eligible_tracks
                                    .get(&at)
                                    .is_none_or(|ids| ids.contains(&p.track_id))
                        })
                        .map(|p| p.track_id)
                        .collect::<Vec<_>>();
                    let mut poses = refined
                        .range(at.saturating_sub(9)..=at.saturating_add(9))
                        .map(|(&frame_index, players)| PoseFrame {
                            frame_index,
                            players: players.clone(),
                        })
                        .collect::<Vec<_>>();
                    if poses.is_empty() {
                        if let Some((root, fusion, interpolation)) = pose_source {
                            poses = pose_frames_policy(
                                root,
                                fusion,
                                evidence_frames,
                                Some(interpolation),
                                refined,
                            )?;
                        }
                    }
                    resolve_motion_attribution(
                        &event,
                        evidence_frames,
                        &poses,
                        (width, height),
                        settings,
                        &eligible,
                        court,
                        prior,
                    )
                } else {
                    event.clone()
                };
                finalize_contact_type(
                    &mut resolved,
                    evidence_frames,
                    &classification_poses,
                    (width, height),
                    settings,
                );
                let ready = if ground_stage.is_some() {
                    if resolved.action_prediction.as_ref().is_some_and(|p| {
                        p.kind == volley_core::action_prediction::ActionKind::Serve
                    }) {
                        resolved.action_prediction = None;
                    }
                    pending.replace((event, resolved))
                } else {
                    select_pending_touch_by(&mut pending, (event, resolved), separation, |p| &p.0)
                };
                if let Some((_, last)) = ready {
                    if ground_stage.is_none() {
                        snap_initial_serve(&mut initial_serves, &last);
                    }
                    emitted_touch_frames.push(last.frame_index);
                    let typed = emit_contextual_touch(
                        &mut writer,
                        &mut output_hash,
                        last,
                        &mut previous_touch,
                        windows,
                        rally_starts,
                        &ground_contacts,
                        court,
                        net,
                        (width, height),
                    )?;
                    classified.set(classified.get() + u64::from(typed));
                    emitted += 1;
                }
            }
        }
        Ok(())
    };
    for index in 0..count {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let bytes = reader.line()?.ok_or("CPU tracked frame JSONL truncated")?;
        let Some(&(window_start, window_end)) = windows.get(window_index) else {
            continue;
        };
        if index < window_start {
            continue;
        }
        let raw: TrackedFrame = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Invalid CPU tracked frame: {e}"))?;
        let measured = measured_track_poses(&raw);
        let visible_rear = raw
            .tracked_players
            .iter()
            .filter_map(|p| {
                let visible = p
                    .visible_regions
                    .as_ref()
                    .filter(|r| !r.is_empty() || p.pose.is_some())?;
                let full = p.full_track_box?;
                if p.occluding_track_ids.is_empty() {
                    return None;
                }
                Some(OccludedTouchTrack {
                    track_id: p.track_id,
                    full,
                    visible: visible.clone(),
                    fronts: p.occluding_track_ids.clone(),
                })
            })
            .collect::<Vec<_>>();
        if !visible_rear.is_empty() {
            occluded.insert(index, visible_rear);
        }
        let has_visibility = raw
            .tracked_players
            .iter()
            .any(|p| p.visible_regions.is_some());
        if has_visibility {
            let ids = raw
                .tracked_players
                .iter()
                .filter(|p| {
                    p.visible_regions.as_ref().is_some_and(Vec::is_empty) && p.pose.is_none()
                })
                .map(|p| p.track_id)
                .collect::<BTreeSet<_>>();
            if !ids.is_empty() {
                hidden.insert(index, ids);
            }
        }
        if !measured.is_empty() || has_visibility {
            refined.insert(index, measured);
        }
        buffer.push_back(transform_frame(raw, index)?);
        while next_emit + (CHUNK + HALO) as u64 <= index + 1 {
            let end = next_emit + CHUNK as u64;
            process_block(
                next_emit,
                end,
                &buffer,
                &refined,
                &hidden,
                &occluded,
                (window_start, window_end),
            )?;
            completed_frames += end - next_emit;
            next_emit = end;
            if let Some(report) = on_progress.as_deref_mut() {
                report(completed_frames, scoped_frames, classified.get())?;
            }
            while buffer
                .front()
                .is_some_and(|row| row.frame_index < next_emit.saturating_sub(HALO as u64))
            {
                buffer.pop_front();
            }
            refined.retain(|frame, _| *frame >= next_emit.saturating_sub(HALO as u64));
            hidden.retain(|frame, _| *frame >= next_emit.saturating_sub(HALO as u64));
            occluded.retain(|frame, _| *frame >= next_emit.saturating_sub(HALO as u64));
        }
        if index == window_end {
            while next_emit <= window_end {
                let end = (next_emit + CHUNK as u64).min(window_end + 1);
                process_block(
                    next_emit,
                    end,
                    &buffer,
                    &refined,
                    &hidden,
                    &occluded,
                    (window_start, window_end),
                )?;
                completed_frames += end - next_emit;
                next_emit = end;
                if let Some(report) = on_progress.as_deref_mut() {
                    report(completed_frames, scoped_frames, classified.get())?;
                }
                while buffer
                    .front()
                    .is_some_and(|row| row.frame_index < next_emit.saturating_sub(HALO as u64))
                {
                    buffer.pop_front();
                }
            }
            buffer.clear();
            refined.clear();
            hidden.clear();
            occluded.clear();
            window_index += 1;
            next_emit = windows
                .get(window_index)
                .map(|(start, _)| *start)
                .unwrap_or(count);
        }
    }
    if reader.line()?.is_some() {
        return Err("CPU replay has extra undeclared frames".into());
    }
    if reader.finish() != expected_sha {
        return Err("CPU replay SHA-256 changed while reading Touch input".into());
    }
    if let Some((_, last)) = pending {
        if ground_stage.is_none() {
            snap_initial_serve(&mut initial_serves, &last);
        }
        emitted_touch_frames.push(last.frame_index);
        let typed = emit_contextual_touch(
            &mut writer,
            &mut output_hash,
            last,
            &mut previous_touch,
            windows,
            rally_starts,
            &ground_contacts,
            court,
            net,
            (width, height),
        )?;
        classified.set(classified.get() + u64::from(typed));
        emitted += 1;
    }
    if let (Some(report), Some(_)) = (on_progress, primary_breaks) {
        report(completed_frames, scoped_frames, classified.get())?;
    }
    writer
        .flush()
        .map_err(|e| format!("Flush physical touch candidates: {e}"))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|e| format!("Sync physical touch candidates: {e}"))?;
    if let Some(intervals) = preliminary_intervals {
        if let Some(stage) = ground_stage {
            if emitted_touch_frames
                .iter()
                .copied()
                .ne(stage.breaks.iter().map(|impact| impact.frame as u64))
                || initial_serves.len() != stage.serves.len()
            {
                return Err("Touch Attribution changed the Rally Detector event list".into());
            }
        } else if let (Some(stabilized), Some(court)) = (stabilized, court) {
            ground_stage::reconcile_terminal_net_returns(
                &stabilized.motion,
                court,
                intervals,
                &emitted_touch_frames,
                |frame| {
                    primary_breaks.is_some_and(|b| {
                        b.binary_search_by_key(&(frame as i64), |v| v.frame).is_ok()
                    })
                },
                &mut ground_contacts,
                &mut net_contacts,
            )?;
        }
        let path = output.with_file_name("initial_serve_proposals.partial.json");
        fs::write(
            &path,
            serde_json::to_vec(&json!({"initial_serve_proposals":initial_serves,"ground_contacts":ground_contacts,"net_contacts":net_contacts})).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Save initial serve proposals: {e}"))?;
    }
    Ok((
        format!("{:x}", output_hash.finalize()),
        emitted,
        motion_candidates,
    ))
}
