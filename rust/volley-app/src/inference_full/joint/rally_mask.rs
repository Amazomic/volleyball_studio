use super::super::RawDetection;
use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicBool;
use volley_core::ball_interpolation::{
    stabilize_ball_motion, BallStabilizerSettings, ScoredBallSample, StabilizedBallMotion,
    BALL_STABILIZER_ALGORITHM_VERSION,
};
use volley_core::rally_reconstruction::ball_hold::{BALL_HOLD_VERSION, HOLD_FRAMES};
use volley_core::rally_reconstruction::serve_flight::{
    preceding_side_exit_contact, serve_candidates, ServeFlightDetector, SERVE_FLIGHT_VERSION,
};
use volley_core::rally_reconstruction::under_net::UNDER_NET_VERSION;
use volley_core::{
    court_geometry::CourtTransform,
    motion::{GroundContact, TrajectoryBreak},
};

#[derive(Debug, Serialize)]
struct RallyBallStabilizer {
    algorithm: &'static str,
    settings: BallStabilizerSettings,
    continuity: volley_core::ball_interpolation::RallyContinuityStats,
}

#[derive(Debug)]
pub(super) struct RallyDetection {
    pub mask: RallyMask,
    pub contacts: Vec<GroundContact>,
    pub impacts: Vec<TrajectoryBreak>,
}

const CONTEXT_FRAMES: u64 = 30;
const MIN_DETECTIONS: usize = 45;
const MIN_GAMEPLAY_CONTACTS: usize = 3;
pub(crate) const GAMEPLAY_CONTACT_FILTER_VERSION: &str = "serve_plus_two_non_surface_breaks_v1";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PrimaryRallySettings {
    pub min_trajectory_seconds: f64,
    pub merge_gap_seconds: f64,
    pub camera_return_seconds: f64,
    pub stationary_ball_ms: u32,
    pub min_touch_candidates: u64,
    pub max_without_touch_frames: u64,
    pub padding_before_ms: u32,
    pub padding_after_ms: u32,
}
impl Default for PrimaryRallySettings {
    fn default() -> Self {
        Self {
            min_trajectory_seconds: crate::cpu_retrack::ball_track::CONTINUOUS_MIN_SECONDS,
            camera_return_seconds: crate::cpu_retrack::ball_track::DEFAULT_CAMERA_RETURN_SECONDS,
            merge_gap_seconds: crate::cpu_retrack::ball_track::CONTINUOUS_MERGE_SECONDS,
            stationary_ball_ms: crate::cpu_retrack::ball_track::DEFAULT_STATIONARY_BALL_MS,
            min_touch_candidates: MIN_GAMEPLAY_CONTACTS as u64,
            max_without_touch_frames: volley_core::rally_reconstruction::RallySettings::default()
                .max_without_touch_frames,
            padding_before_ms: 500,
            padding_after_ms: 500,
        }
    }
}
impl PrimaryRallySettings {
    pub fn validate(self) -> Result<(), String> {
        if !self.min_trajectory_seconds.is_finite()
            || !(0.1..=120.0).contains(&self.min_trajectory_seconds)
        {
            return Err(
                "Минимальная непрерывная траектория должна быть от 0,1 до 120 секунд".into(),
            );
        }
        if !self.merge_gap_seconds.is_finite() || !(0.0..=60.0).contains(&self.merge_gap_seconds) {
            return Err("Объединение розыгрышей должно быть от 0 до 60 секунд".into());
        }
        if !(0.0..=10.0).contains(&self.camera_return_seconds) {
            return Err("Invalid camera return window".into());
        }
        if !(1..=10).contains(&self.min_touch_candidates) {
            return Err("Invalid rally contact minimum".into());
        }
        if !(90..=900).contains(&self.max_without_touch_frames) {
            return Err("Invalid rally touch timeout".into());
        }
        if self.padding_before_ms > 60_000 || self.padding_after_ms > 60_000 {
            return Err("Добавление времени к розыгрышу должно быть от 0 до 60000 мс".into());
        }
        crate::cpu_retrack::ball_track::stationary_ball_intervals(&[], self.stationary_ball_ms)?;
        Ok(())
    }
}

fn opening_strike(points: &[Option<[f64; 2]>], launch: u64, end: u64, touches: &[u64]) -> u64 {
    let first = touches.partition_point(|&frame| frame < launch);
    let Some(&strike) = touches.get(first) else {
        return launch;
    };
    if strike <= launch || strike > launch + 12 || strike + 4 > end {
        return launch;
    }
    let point = |frame: u64| points.get(frame as usize).copied().flatten();
    let (Some(start), Some(hit), Some(out)) = (point(launch), point(strike), point(strike + 4))
    else {
        return launch;
    };
    let travel = (start[0] - hit[0]).hypot(start[1] - hit[1]);
    let departure = (out[0] - hit[0]).hypot(out[1] - hit[1]);
    if strike == launch + 1
        && travel < 0.02
        && (hit[1] - start[1]).abs() < 0.005
        && hit[1] - out[1] >= 0.15
    {
        return launch;
    }
    if (hit[1] - start[1] >= 0.01 && hit[1] - out[1] >= 0.01)
        || (travel < 0.04 && departure >= 0.005 && hit[1] >= start[1] - 0.01)
    {
        strike
    } else {
        launch
    }
}

fn touch_timeout_end(
    launch: u64,
    end: u64,
    touch_frames: &[u64],
    max_gap: u64,
    return_frames: usize,
    trajectory: &StabilizedBallMotion,
) -> Option<u64> {
    let points = trajectory.points.get(launch as usize..=end as usize)?;
    let mut anchor = launch;
    for frame in touch_frames
        .iter()
        .copied()
        .skip(touch_frames.partition_point(|&f| f <= launch))
        .take_while(|&f| f <= end)
        .chain(std::iter::once(end))
    {
        while frame > anchor + max_gap {
            let Some(entry) = (anchor..=anchor + max_gap).find_map(|exit| {
                crate::cpu_retrack::ball_track::camera_return(
                    points,
                    (exit - launch) as usize,
                    return_frames,
                )
            }) else {
                break;
            };
            anchor = launch + entry as u64;
        }
        if frame > anchor + max_gap {
            break;
        }
        anchor = frame.max(anchor);
    }
    let deadline = anchor.saturating_add(max_gap);
    if end <= deadline {
        return None;
    }
    let last_visible = trajectory
        .points
        .get(anchor as usize..=deadline as usize)?
        .iter()
        .rposition(Option::is_some)
        .map_or(deadline, |offset| anchor + offset as u64);
    Some(last_visible)
}

fn terminal_loss_end(trajectory: &StabilizedBallMotion, end: u64) -> Option<u64> {
    let end = usize::try_from(end).ok()?;
    let mut last = end;
    for (frame, point) in trajectory.points.iter().enumerate().skip(end + 1).take(9) {
        if frame - last > 4 {
            break;
        }
        if point.is_some() {
            last = frame;
        }
    }
    let point = trajectory.points.get(last).copied().flatten()?;
    let following = trajectory.points.get(last + 1..=last + 45)?;
    (point[1] > 0.10 && following.iter().all(Option::is_none)).then_some(last as u64)
}

fn pad_rally_intervals(
    intervals: &[(u64, u64)],
    frames: u64,
    before_ms: u32,
    after_ms: u32,
) -> Vec<(u64, u64)> {
    let to_frames = |ms: u32| (u64::from(ms) * 30 + 500) / 1000;
    let before = to_frames(before_ms);
    let after = to_frames(after_ms);
    let mut padded: Vec<_> = intervals
        .iter()
        .map(|&(start, end)| {
            (
                start.saturating_sub(before),
                end.saturating_add(after).min(frames.saturating_sub(1)),
            )
        })
        .collect();
    for i in 1..padded.len() {
        padded[i - 1].1 = padded[i - 1].1.min(intervals[i].0 - 1);
        padded[i].0 = padded[i].0.max(intervals[i - 1].1 + 1);
        if padded[i - 1].1 >= padded[i].0 {
            let left = intervals[i - 1].1;
            let right = intervals[i].0;
            let split = (left + (right - left - 1) / 2)
                .clamp(padded[i].0.max(left), padded[i - 1].1.min(right - 1));
            padded[i - 1].1 = split;
            padded[i].0 = split + 1;
        }
    }
    padded
}

#[cfg(test)]
fn merge_rally_intervals(intervals: &[(u64, u64)], gap_seconds: f64) -> Vec<(u64, u64)> {
    crate::cpu_retrack::ball_track::merge_continuous_intervals(intervals, gap_seconds)
        .expect("validated continuous rally merge gap")
}

#[derive(Debug, Serialize)]
pub(super) struct RallyMask {
    schema: &'static str,
    source_frame_count: u64,
    min_trajectory_seconds: f64,
    merge_gap_seconds: f64,
    camera_return_seconds: f64,
    min_rally_seconds: f64,
    stationary_ball_ms: u32,
    max_without_touch_frames: u64,
    padding_before_ms: u32,
    padding_after_ms: u32,
    pub(super) rally_intervals: Vec<(u64, u64)>,
    stationary_intervals: Vec<(u64, u64)>,
    unobserved_intervals: Vec<(u64, u64)>,
    movement_filter_version: &'static str,
    serve_flight_version: &'static str,
    serve_flight_geometry_available: bool,
    serve_candidates: Vec<u64>,
    rejected_no_serve: Vec<(u64, u64)>,
    gameplay_contact_filter_version: &'static str,
    minimum_gameplay_contacts: usize,
    gameplay_contact_filter_applied: bool,
    gameplay_contact_counts: Vec<(u64, u64, usize)>,
    rejected_insufficient_touches: Vec<(u64, u64)>,
    #[serde(skip)]
    net_frames: Vec<u64>,
    #[serde(skip)]
    player_frames: Vec<u64>,
    #[serde(skip)]
    serve_launches: Vec<((u64, u64), u64)>,
    #[serde(skip)]
    serve_contact_cutoffs: Vec<((u64, u64), u64)>,
    terminal_loss_intervals: Vec<(u64, u64)>,
    touch_timeout_intervals: Vec<(u64, u64)>,
    under_net_version: &'static str,
    under_net_intervals: Vec<(u64, u64)>,
    ball_hold_version: &'static str,
    ball_hold_intervals: Vec<(u64, u64)>,
    context_seconds: f64,
    observed_ball_frames: usize,
    ball_stabilizer: RallyBallStabilizer,
    pub detected: Vec<(u64, u64)>,
    pub merged: Vec<(u64, u64)>,
    pub selected: Vec<(u64, u64)>,
    pub uncertain: Vec<(u64, u64)>,
    pub fallback_reason: Option<&'static str>,
}

impl RallyMask {
    pub(super) fn rally_events(&self, contacts: &[GroundContact]) -> serde_json::Value {
        let (mut nets, mut sands) = (0, 0);
        let mut events = Vec::with_capacity(self.merged.len());
        let (mut holds, mut crossings) = (0, 0);
        for &(start, end) in &self.merged {
            let inside = |&frame: &u64| (start..=end).contains(&frame);
            let net = self
                .net_frames
                .iter()
                .copied()
                .filter(inside)
                .collect::<Vec<_>>();
            let sand = contacts
                .iter()
                .map(|c| c.frame)
                .filter(inside)
                .collect::<Vec<_>>();
            let serve = self
                .serve_launches
                .iter()
                .find_map(|&(interval, frame)| (interval == (start, end)).then_some(frame));
            let players = self
                .player_frames
                .iter()
                .copied()
                .filter(inside)
                .collect::<Vec<_>>();
            nets += net.len();
            sands += sand.len();
            let interval = (start, end);
            let reason = if self.ball_hold_intervals.contains(&interval) {
                holds += 1;
                "hold"
            } else if self.under_net_intervals.contains(&interval) {
                crossings += 1;
                "under_net"
            } else if self.touch_timeout_intervals.contains(&interval) {
                "touch_timeout"
            } else if sand.contains(&end) {
                "sand"
            } else if self.terminal_loss_intervals.contains(&interval) {
                "lost"
            } else {
                "motion_end"
            };
            events.push(serde_json::json!({
                "start":start,"end":end,"end_reason":reason,"serve_candidate":serve,
                "player_candidates":players,"net":net,"sand":sand
            }));
        }
        serde_json::json!({
            "schema":"volley-primary-rally-events/1","intervals":events,
            "counts":{"serve_detector":self.serve_candidates.len(),
                      "net_detector":nets,"sand_detector":sands,"under_net_detector":self.serve_flight_geometry_available.then_some(crossings),"ball_hold_detector":self.serve_flight_geometry_available.then_some(holds)}
        })
    }

    pub(super) fn restrict_to_confirmed(&mut self) {
        let mut selected: Vec<(u64, u64)> = Vec::new();
        for (&(start, end), &(padded_start, padded_end)) in
            self.merged.iter().zip(&self.rally_intervals)
        {
            let left = start.saturating_sub(CONTEXT_FRAMES).min(padded_start);
            let right = end
                .saturating_add(CONTEXT_FRAMES)
                .min(self.source_frame_count - 1)
                .max(padded_end);
            if let Some(last) = selected.last_mut() {
                if left <= last.1.saturating_add(1) {
                    last.1 = last.1.max(right);
                    continue;
                }
            }
            selected.push((left, right));
        }
        self.selected = selected;
    }
    fn filter_minimum_gameplay_contacts(
        &mut self,
        touch_frames: &[u64],
        surface_frames: &[u64],
        trajectory: &StabilizedBallMotion,
        stabilizer_settings: BallStabilizerSettings,
    ) -> Result<(), String> {
        if !self.serve_flight_geometry_available {
            return Ok(());
        }
        self.gameplay_contact_filter_applied = true;
        let mut touches = touch_frames.to_vec();
        touches.sort_unstable();
        touches.dedup();
        let mut surfaces = surface_frames.to_vec();
        surfaces.sort_unstable();
        surfaces.dedup();
        let mut retained = Vec::new();
        let mut padded = Vec::new();
        for (&interval, &padding) in self.merged.iter().zip(&self.rally_intervals) {
            let (start, end) = interval;
            let cutoff = self
                .serve_contact_cutoffs
                .iter()
                .find_map(|&(bounds, cutoff)| (bounds == interval).then_some(cutoff))
                .ok_or("Missing opening serve for confirmed rally")?;
            let first = touches.partition_point(|&frame| frame <= cutoff);
            let last = touches.partition_point(|&frame| frame <= end);
            let hold_or_under_net = self.ball_hold_intervals.contains(&interval)
                || self.under_net_intervals.contains(&interval);
            let players = touches[first.min(last)..last]
                .iter()
                .filter(|&&frame| {
                    let i = surfaces.partition_point(|&surface| surface < frame.saturating_sub(3));
                    !surfaces
                        .get(i)
                        .is_some_and(|&surface| surface <= frame.saturating_add(3))
                        && !(hold_or_under_net && frame == end)
                })
                .copied()
                .collect::<Vec<_>>();
            let count = usize::from(cutoff <= end) + players.len();
            self.gameplay_contact_counts.push((start, end, count));
            if count >= self.minimum_gameplay_contacts {
                self.player_frames.extend(players);
                retained.push(interval);
                padded.push(padding);
            } else {
                self.rejected_insufficient_touches.push(interval);
            }
        }
        if self.rejected_insufficient_touches.is_empty() {
            return Ok(());
        }
        self.merged = retained;
        self.rally_intervals = padded;
        self.terminal_loss_intervals
            .retain(|i| self.merged.binary_search(i).is_ok());
        self.touch_timeout_intervals
            .retain(|i| self.merged.binary_search(i).is_ok());
        self.under_net_intervals
            .retain(|i| self.merged.binary_search(i).is_ok());
        self.ball_hold_intervals
            .retain(|i| self.merged.binary_search(i).is_ok());
        self.uncertain.retain(|&(start, end)| {
            !self
                .rejected_insufficient_touches
                .iter()
                .any(|&(left, right)| left <= end && right >= start)
        });
        self.ball_stabilizer.continuity =
            trajectory.rally_continuity(&self.merged, stabilizer_settings)?;
        if self.merged.is_empty() {
            self.fallback_reason = Some("insufficient_gameplay_contacts");
        }
        if self.fallback_reason.is_some() {
            self.selected.clear();
            return Ok(());
        }
        self.restrict_to_confirmed();
        for &(start, end) in &self.uncertain {
            self.selected.push((
                start.saturating_sub(CONTEXT_FRAMES),
                end.saturating_add(CONTEXT_FRAMES)
                    .min(self.source_frame_count - 1),
            ));
        }
        self.selected.sort_unstable();
        let mut normalized = Vec::<(u64, u64)>::new();
        for (start, end) in self.selected.drain(..) {
            if let Some(last) = normalized.last_mut() {
                if start <= last.1.saturating_add(1) {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            normalized.push((start, end));
        }
        self.selected = normalized;
        Ok(())
    }

    #[cfg(test)]
    pub fn from_ball_samples(
        samples: &[RawDetection],
        frames: u64,
        settings: PrimaryRallySettings,
    ) -> Result<Self, String> {
        Self::with_ball_stabilizer(
            samples,
            frames,
            settings,
            BallStabilizerSettings::default(),
            |_, _| Ok(Vec::new()),
        )
        .map(|(mask, _)| mask)
    }

    #[cfg(test)]
    fn with_ball_stabilizer(
        samples: &[RawDetection],
        frames: u64,
        settings: PrimaryRallySettings,
        stabilizer_settings: BallStabilizerSettings,
        ground_frames: impl FnOnce(&StabilizedBallMotion, &[(u64, u64)]) -> Result<Vec<u64>, String>,
    ) -> Result<(Self, StabilizedBallMotion), String> {
        let trajectory = Self::stabilize(samples, frames, stabilizer_settings)?;
        let mask = Self::from_stabilized(
            &trajectory,
            settings,
            stabilizer_settings,
            None,
            ground_frames,
        )?;
        Ok((mask, trajectory))
    }

    pub(super) fn stabilize(
        samples: &[RawDetection],
        frames: u64,
        stabilizer_settings: BallStabilizerSettings,
    ) -> Result<StabilizedBallMotion, String> {
        let len = usize::try_from(frames).map_err(|_| "Rally mask frame count overflow")?;
        if len == 0 || len > 48 * 3600 * 30 {
            return Err("Rally mask video duration out of range".into());
        }
        let samples = samples
            .iter()
            .filter(|sample| sample.class_name == "ball")
            .filter_map(|sample| {
                let frame = usize::try_from(sample.frame_index).ok()?;
                let rect = sample.bbox_xyxy_norm;
                if frame >= len
                    || !sample.score.is_finite()
                    || rect
                        .iter()
                        .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
                    || rect[0] >= rect[2]
                    || rect[1] >= rect[3]
                {
                    return None;
                }
                Some(ScoredBallSample {
                    frame,
                    point: [
                        f64::from((rect[0] + rect[2]) * 0.5),
                        f64::from((rect[1] + rect[3]) * 0.5),
                    ],
                    confidence: sample.score,
                })
            })
            .collect::<Vec<_>>();
        Ok(stabilize_ball_motion(&samples, len, stabilizer_settings)?)
    }

    #[cfg(test)]
    pub(super) fn detect(
        trajectory: &StabilizedBallMotion,
        settings: PrimaryRallySettings,
        stabilizer_settings: BallStabilizerSettings,
        court: Option<&CourtTransform>,
        dimensions: (u32, u32),
        cancelled: &AtomicBool,
    ) -> Result<RallyDetection, String> {
        Self::detect_pass(
            None,
            trajectory,
            settings,
            stabilizer_settings,
            court,
            dimensions,
            cancelled,
            |_| Ok(()),
        )
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn detect_continuous(
        cached_impacts: Option<Vec<TrajectoryBreak>>,
        trajectory: &StabilizedBallMotion,
        settings: PrimaryRallySettings,
        stabilizer_settings: BallStabilizerSettings,
        court: Option<&CourtTransform>,
        dimensions: (u32, u32),
        cancelled: &AtomicBool,
        stage: impl FnMut(&'static str) -> Result<(), String>,
    ) -> Result<RallyDetection, String> {
        let mut detection = Self::detect_pass(
            cached_impacts,
            trajectory,
            settings,
            stabilizer_settings,
            court,
            dimensions,
            cancelled,
            stage,
        )?;
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err("cancelled".into());
        }
        if detection.mask.serve_flight_geometry_available {
            let mut surfaces = detection
                .contacts
                .iter()
                .map(|contact| contact.frame)
                .collect::<Vec<_>>();
            surfaces.extend_from_slice(&detection.mask.net_frames);
            let touches = detection
                .impacts
                .iter()
                .filter_map(|impact| u64::try_from(impact.frame).ok())
                .collect::<Vec<_>>();
            detection.mask.filter_minimum_gameplay_contacts(
                &touches,
                &surfaces,
                trajectory,
                stabilizer_settings,
            )?;
        } else {
            detection.mask.player_frames = detection
                .impacts
                .iter()
                .filter_map(|b| u64::try_from(b.frame).ok())
                .filter(|f| {
                    !detection
                        .mask
                        .net_frames
                        .iter()
                        .chain(detection.contacts.iter().map(|c| &c.frame))
                        .any(|s| s.abs_diff(*f) <= 3)
                })
                .collect();
            let mask = &mut detection.mask;
            for &(start, end) in &mask.merged {
                let launch = mask
                    .serve_candidates
                    .iter()
                    .copied()
                    .find(|&at| at >= start && at <= end.min(start + 45))
                    .unwrap_or(start);
                let strike = opening_strike(&trajectory.points, launch, end, &mask.player_frames);
                mask.serve_launches.push(((start, end), strike));
                mask.player_frames
                    .retain(|&frame| frame < start || frame > strike);
            }
        }
        let mask = &mut detection.mask;
        if !mask.rally_intervals.is_empty() {
            let frames = mask.source_frame_count;
            let intervals = crate::cpu_touches::align_primary_intervals(
                &mask.rally_intervals,
                frames,
                frames / 9 * 9,
            )?;
            if intervals.len() != mask.merged.len() {
                return Err("Confirmed rally outside the replay timeline".into());
            }
            mask.rally_intervals = intervals;
        }
        Ok(detection)
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn detect_pass(
        cached_impacts: Option<Vec<TrajectoryBreak>>,
        trajectory: &StabilizedBallMotion,
        settings: PrimaryRallySettings,
        stabilizer_settings: BallStabilizerSettings,
        court: Option<&CourtTransform>,
        dimensions: (u32, u32),
        cancelled: &AtomicBool,
        mut stage: impl FnMut(&'static str) -> Result<(), String>,
    ) -> Result<RallyDetection, String> {
        let mut contacts = Vec::new();
        stage("Serve Detector")?;
        let mut net_frames = Vec::new();
        let reuse = cached_impacts.is_some();
        let impacts = match cached_impacts {
            Some(impacts) => impacts,
            None => crate::cpu_touches::trajectory_breaks(trajectory, dimensions, cancelled)?,
        };
        let breaks = impacts
            .iter()
            .filter_map(|impact| u64::try_from(impact.frame).ok())
            .collect::<Vec<_>>();
        let serve_detector = court.and_then(ServeFlightDetector::new);
        let mut mask = Self::from_stabilized_with_contacts(
            trajectory,
            settings,
            stabilizer_settings,
            serve_detector.as_ref(),
            Some(breaks),
            &mut stage,
            |motion, intervals, stage| {
                if !reuse {
                    stage("Touch Detector")?;
                }
                stage("Net Detector")?;
                if let Some(court) = court {
                    for impact in &impacts {
                        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                            return Err("cancelled".into());
                        }
                        if let Ok(frame) = u64::try_from(impact.frame) {
                            if crate::cpu_touches::ground_stage::net_contact(
                                motion,
                                impact,
                                court,
                                dimensions.0,
                                dimensions.1,
                            )
                            .is_some()
                            {
                                net_frames.push(frame);
                            }
                        }
                    }
                }
                stage("Sand Detector")?;
                contacts = crate::cpu_touches::ground_stage::candidates(
                    motion,
                    &impacts,
                    intervals,
                    court,
                    dimensions.0,
                    dimensions.1,
                    cancelled,
                )?;

                Ok(contacts.iter().map(|contact| contact.frame).collect())
            },
        )?;
        mask.net_frames = net_frames;
        Ok(RallyDetection {
            mask,
            contacts,
            impacts,
        })
    }

    #[cfg(test)]
    fn from_stabilized(
        trajectory: &StabilizedBallMotion,
        settings: PrimaryRallySettings,
        stabilizer_settings: BallStabilizerSettings,
        serve_detector: Option<&ServeFlightDetector>,
        ground_candidates: impl FnOnce(&StabilizedBallMotion, &[(u64, u64)]) -> Result<Vec<u64>, String>,
    ) -> Result<Self, String> {
        Self::from_stabilized_with_contacts(
            trajectory,
            settings,
            stabilizer_settings,
            serve_detector,
            None,
            &mut |_| Ok(()),
            |motion, intervals, _| ground_candidates(motion, intervals),
        )
    }

    fn from_stabilized_with_contacts(
        trajectory: &StabilizedBallMotion,
        settings: PrimaryRallySettings,
        stabilizer_settings: BallStabilizerSettings,
        serve_detector: Option<&ServeFlightDetector>,
        mut touch_frames: Option<Vec<u64>>,
        stage: &mut dyn FnMut(&'static str) -> Result<(), String>,
        ground_candidates: impl FnOnce(
            &StabilizedBallMotion,
            &[(u64, u64)],
            &mut dyn FnMut(&'static str) -> Result<(), String>,
        ) -> Result<Vec<u64>, String>,
    ) -> Result<Self, String> {
        settings.validate()?;
        let frames = trajectory.points.len() as u64;
        let observed_ball_frames = trajectory.observed_frames;
        let mut points = trajectory.points.clone();
        let return_frames = (settings.camera_return_seconds * 30.0).floor() as usize;
        let motion = crate::cpu_retrack::ball_track::analyze_moving_ball_with_return(
            &points,
            return_frames,
            settings.min_trajectory_seconds,
            settings.merge_gap_seconds,
            settings.stationary_ball_ms,
        )?;
        let candidates = if serve_detector.is_some() {
            motion.preliminary
        } else {
            motion.merged
        };
        let mut openings = std::collections::BTreeMap::new();
        if let Some(detector) = serve_detector {
            for &(start, _) in candidates.iter().chain(&motion.detected) {
                openings.entry(start).or_insert_with(|| {
                    detector.opening_candidates(trajectory, (start, frames.saturating_sub(1)))
                });
            }
        }
        if let Some(touches) = &mut touch_frames {
            touches.sort_unstable();
            touches.dedup();
        }
        let idle_limit = |start: u64| {
            let previous_idle = motion
                .stationary
                .partition_point(|&(_, right)| right < start);
            previous_idle
                .checked_sub(1)
                .map_or(0, |index| motion.stationary[index].1.saturating_add(1))
        };
        let mut calibrated = openings
            .iter()
            .filter_map(|(&start, flights)| {
                flights
                    .select(start, frames.saturating_sub(1), idle_limit(start))
                    .map(|(launch, _, _)| launch)
            })
            .collect::<Vec<_>>();
        calibrated.sort_unstable();
        let launches = serve_candidates(
            trajectory,
            touch_frames.as_deref().unwrap_or_default(),
            &calibrated,
            serve_detector,
            &motion.stationary,
        );
        let mut ground_frames = ground_candidates(trajectory, &candidates, stage)?;
        ground_frames.sort_unstable();
        ground_frames.dedup();
        let detected = motion.detected;
        let mut grounded_intervals = Vec::new();
        let mut short_grounded = Vec::new();
        let mut short_lost = Vec::new();
        let mut terminal_loss_intervals = Vec::new();
        let minimum = crate::cpu_retrack::ball_track::MIN_RALLY_FRAMES;
        let confirmed_minimum = crate::cpu_retrack::ball_track::MIN_CONFIRMED_GROUNDED_RALLY_FRAMES;
        let preroll = u64::from(
            settings
                .padding_before_ms
                .min(PrimaryRallySettings::default().padding_before_ms),
        ) * 30
            / 1000;
        let postroll = u64::from(
            settings
                .padding_after_ms
                .min(PrimaryRallySettings::default().padding_after_ms),
        ) * 30
            / 1000;
        for (mut start, end) in candidates {
            let initial_start = start;
            loop {
                let index = ground_frames.partition_point(|&frame| frame < start);
                let Some(&ground) = ground_frames.get(index).filter(|&&frame| frame <= end) else {
                    let lost = serve_detector
                        .is_some()
                        .then(|| terminal_loss_end(trajectory, end))
                        .flatten();
                    let end = lost.unwrap_or(end);
                    if lost.is_some() {
                        terminal_loss_intervals.push((start, end));
                    }
                    let length = end - start + 1;
                    if lost.is_some()
                        && length < minimum
                        && length + start.min(preroll) + postroll >= minimum
                    {
                        short_lost.push((start, end));
                    }
                    grounded_intervals.push((start, end));
                    break;
                };
                let length = ground - start + 1;
                if length < minimum
                    && ((start == initial_start && length + start.min(preroll) >= minimum)
                        || (serve_detector.is_some() && length >= confirmed_minimum))
                {
                    short_grounded.push((start, ground));
                }
                grounded_intervals.push((start, ground));
                let next = detected.partition_point(|&(left, _)| left <= ground);
                let Some(&(next_start, _)) = detected.get(next).filter(|&&(left, _)| left <= end)
                else {
                    break;
                };
                start = next_start;
            }
        }
        let short_timeout_candidates = grounded_intervals
            .iter()
            .copied()
            .filter(|&(start, end)| {
                serve_detector.is_some()
                    && touch_frames.is_some()
                    && end - start >= settings.max_without_touch_frames
                    && end - start + 1 < minimum
            })
            .collect::<Vec<_>>();
        let opening_limit = |start: u64| {
            let previous_ground = ground_frames.partition_point(|&frame| frame < start);
            let floor_limit = previous_ground
                .checked_sub(1)
                .map_or(0, |index| ground_frames[index].saturating_add(1));
            floor_limit.max(idle_limit(start))
        };
        let opening_for = |start: u64, end: u64, limit: u64| {
            let geometry = openings[&start].select(start, end, limit);
            let first = start.saturating_sub(90).max(limit);
            let candidate = launches
                .get(launches.partition_point(|&f| f < first))
                .copied()
                .filter(|&f| f <= end.min(start + 45));
            match (geometry, candidate) {
                (Some((launch, _, crossing)), _)
                    if launches
                        .iter()
                        .any(|&f| f >= limit && f <= end && f.abs_diff(launch) <= 90) =>
                {
                    Some((launch, crossing, true))
                }
                (_, Some(launch)) => Some((launch, launch.saturating_add(3).min(end), false)),
                _ => None,
            }
        };
        let mut probes = std::collections::BTreeSet::new();
        if serve_detector.is_some() {
            for &(start, end) in &grounded_intervals {
                if (confirmed_minimum..minimum).contains(&(end - start + 1)) {
                    probes.insert((start, end));
                }
                if let Some((_, crossing, _)) = opening_for(start, end, opening_limit(start)) {
                    probes.insert((crossing, end));
                }
            }
        }
        let mut crossings = std::collections::BTreeMap::new();
        let mut holds = std::collections::BTreeMap::new();
        stage("Under Net Detector")?;
        if let Some(detector) = serve_detector {
            for &(start, end) in &probes {
                crossings.insert(
                    (start, end),
                    detector.first_under_net_crossing(trajectory, start, end),
                );
            }
        }
        let first_hold = |detector: &ServeFlightDetector, mut start, end| {
            let points = &trajectory.points[..=end as usize];
            loop {
                let hold = detector.first_ball_hold(trajectory, start, end)?;
                let Some(entry) = crate::cpu_retrack::ball_track::return_during_hold(
                    points,
                    hold as usize,
                    HOLD_FRAMES,
                    return_frames,
                ) else {
                    return Some(hold);
                };
                start = entry as u64;
            }
        };
        stage("Ball Hold Detector")?;
        if let Some(detector) = serve_detector {
            for (start, end) in probes {
                holds.insert((start, end), first_hold(detector, start, end));
            }
        }
        let short_terminal_candidates = grounded_intervals
            .iter()
            .copied()
            .filter(|&(start, end)| {
                (confirmed_minimum..minimum).contains(&(end - start + 1))
                    && (crossings.get(&(start, end)).is_some_and(Option::is_some)
                        || holds.get(&(start, end)).is_some_and(Option::is_some))
            })
            .collect::<Vec<_>>();
        stage("Rally Detector")?;
        let mut merged = crate::cpu_retrack::ball_track::filter_short_rallies(grounded_intervals);
        merged.extend(short_timeout_candidates.iter().copied());
        merged.extend(short_terminal_candidates.iter().copied());
        merged.extend(short_grounded.iter().copied());
        merged.extend(short_lost.iter().copied());
        merged.sort_unstable();
        merged.dedup();
        let mut rejected_no_serve = Vec::new();
        let mut serve_launches = Vec::new();
        let mut serve_contact_cutoffs = Vec::new();
        let mut touch_timeout_intervals = Vec::new();
        let mut under_net_intervals = Vec::new();
        let mut ball_hold_intervals = Vec::new();
        if let Some(detector) = serve_detector {
            let mut earliest = 0;
            merged.retain_mut(|interval| {
                let (start, end) = *interval;
                let original_end = end;
                let limit = earliest.max(opening_limit(start));
                let Some((launch, serve_contact_cutoff, calibrated)) =
                    opening_for(start, end, limit)
                else {
                    rejected_no_serve.push((start, end));
                    return false;
                };
                let visible_return_launch = launch;
                let launch = touch_frames
                    .as_ref()
                    .and_then(|touches| {
                        preceding_side_exit_contact(
                            trajectory,
                            launch,
                            limit,
                            touches,
                            settings.max_without_touch_frames,
                        )
                    })
                    .filter(|&contact| {
                        detector
                            .first_under_net_crossing(trajectory, contact, visible_return_launch)
                            .is_none()
                            && first_hold(detector, contact, visible_return_launch).is_none()
                    })
                    .unwrap_or(launch);
                let lead = launch.saturating_sub(30).max(limit);
                let opening = trajectory.points[lead as usize..launch as usize]
                    .iter()
                    .rposition(Option::is_none)
                    .map_or(lead, |index| lead + index as u64 + 1);
                let timeout = touch_frames.as_ref().and_then(|touches| {
                    touch_timeout_end(
                        visible_return_launch,
                        end,
                        touches,
                        settings.max_without_touch_frames,
                        return_frames,
                        trajectory,
                    )
                });
                let under_net = crossings
                    .get(&(serve_contact_cutoff, end))
                    .copied()
                    .unwrap_or_else(|| {
                        detector.first_under_net_crossing(trajectory, serve_contact_cutoff, end)
                    })
                    .filter(|&frame| {
                        frame < end && timeout.is_none_or(|deadline| frame <= deadline)
                    });
                let hold = holds
                    .get(&(serve_contact_cutoff, end))
                    .copied()
                    .unwrap_or_else(|| first_hold(detector, serve_contact_cutoff, end))
                    .filter(|&frame| {
                        frame <= end
                            && timeout.is_none_or(|deadline| frame < deadline)
                            && under_net.is_none_or(|crossing| frame < crossing)
                            && (ground_frames.binary_search(&end).is_err()
                                || frame.saturating_add(HOLD_FRAMES as u64) < end)
                    });
                let end = if let Some(frame) = hold {
                    ball_hold_intervals.push((opening, frame));
                    frame
                } else if let Some(frame) = under_net {
                    under_net_intervals.push((opening, frame));
                    frame
                } else if let Some(frame) = timeout {
                    touch_timeout_intervals.push((opening, frame));
                    frame
                } else {
                    end
                };
                if hold.is_none()
                    && under_net.is_none()
                    && short_terminal_candidates.contains(&(start, original_end))
                    && !short_timeout_candidates.contains(&(start, original_end))
                    && !short_grounded.contains(&(start, original_end))
                    && !short_lost.contains(&(start, original_end))
                {
                    return false;
                }
                *interval = (opening, end);
                let strike = if calibrated || launch != visible_return_launch {
                    launch
                } else {
                    opening_strike(
                        &trajectory.points,
                        launch,
                        end,
                        touch_frames.as_deref().unwrap_or_default(),
                    )
                };
                serve_launches.push((*interval, strike));
                serve_contact_cutoffs.push((*interval, serve_contact_cutoff.max(strike)));
                for candidates in [&mut short_lost, &mut terminal_loss_intervals] {
                    if let Some(previous) = candidates
                        .iter_mut()
                        .find(|item| **item == (start, original_end))
                    {
                        *previous = *interval;
                    }
                }
                earliest = end.saturating_add(1);
                true
            });
            short_lost.sort_unstable();
            touch_timeout_intervals.sort_unstable();
            under_net_intervals.sort_unstable();
            ball_hold_intervals.sort_unstable();
        }
        let padded = pad_rally_intervals(
            &merged,
            frames,
            settings.padding_before_ms,
            settings.padding_after_ms,
        );
        let merged = merged
            .into_iter()
            .zip(padded)
            .filter_map(|((start, end), (padded_start, padded_end))| {
                (end - padded_start + 1 >= minimum
                    || (serve_detector.is_some()
                        && end - start + 1 >= confirmed_minimum
                        && ground_frames.binary_search(&end).is_ok())
                    || (under_net_intervals.binary_search(&(start, end)).is_ok()
                        && end - start + 1 >= confirmed_minimum)
                    || (ball_hold_intervals.binary_search(&(start, end)).is_ok()
                        && end - start + 1 >= confirmed_minimum)
                    || (touch_timeout_intervals.binary_search(&(start, end)).is_ok()
                        && end - start + 1 >= confirmed_minimum)
                    || (short_lost.binary_search(&(start, end)).is_ok()
                        && padded_end - padded_start + 1 >= minimum))
                    .then_some((start, end))
            })
            .collect::<Vec<_>>();
        terminal_loss_intervals.retain(|interval| {
            merged.binary_search(interval).is_ok()
                && touch_timeout_intervals.binary_search(interval).is_err()
                && under_net_intervals.binary_search(interval).is_err()
                && ball_hold_intervals.binary_search(interval).is_err()
        });
        touch_timeout_intervals.retain(|interval| merged.binary_search(interval).is_ok());
        under_net_intervals.retain(|interval| merged.binary_search(interval).is_ok());
        ball_hold_intervals.retain(|interval| merged.binary_search(interval).is_ok());
        let mut rally_intervals = pad_rally_intervals(
            &merged,
            frames,
            settings.padding_before_ms,
            settings.padding_after_ms,
        );
        for (interval, padded) in merged.iter().zip(&mut rally_intervals) {
            if touch_timeout_intervals.binary_search(interval).is_ok()
                || under_net_intervals.binary_search(interval).is_ok()
                || ball_hold_intervals.binary_search(interval).is_ok()
            {
                padded.1 = interval.1;
            }
        }
        for &(start, end) in &motion.stationary {
            points[start as usize..=end as usize].fill(None);
        }
        let mut selected = Vec::<(u64, u64)>::new();
        for (&(start, end), &(padded_start, padded_end)) in merged.iter().zip(&rally_intervals) {
            let start = start.saturating_sub(CONTEXT_FRAMES).min(padded_start);
            let end = end
                .saturating_add(CONTEXT_FRAMES)
                .min(frames - 1)
                .max(padded_end);
            if let Some(last) = selected.last_mut() {
                if start <= last.1.saturating_add(1) {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            selected.push((start, end));
        }
        let short_motion =
            crate::cpu_retrack::ball_track::continuous_intervals_from_positions(&points, 0.5)?;
        let uncertain = short_motion
            .into_iter()
            .filter(|&(start, end)| {
                if rejected_no_serve
                    .iter()
                    .any(|&(left, right)| left <= end && right >= start)
                {
                    return false;
                }
                let covered = selected
                    .iter()
                    .map(|&(left, right)| {
                        let overlap_start = start.max(left);
                        let overlap_end = end.min(right);
                        if overlap_start > overlap_end {
                            0
                        } else {
                            overlap_end - overlap_start + 1
                        }
                    })
                    .sum::<u64>();
                covered.saturating_mul(2) < end - start + 1
            })
            .collect::<Vec<_>>();
        if !uncertain.is_empty() {
            for &(start, end) in &uncertain {
                selected.push((
                    start.saturating_sub(CONTEXT_FRAMES),
                    end.saturating_add(CONTEXT_FRAMES).min(frames - 1),
                ));
            }
            selected.sort_unstable_by_key(|&(start, end)| (start, end));
            let mut normalized = Vec::<(u64, u64)>::new();
            for (start, end) in selected {
                if let Some(last) = normalized.last_mut() {
                    if start <= last.1.saturating_add(1) {
                        last.1 = last.1.max(end);
                        continue;
                    }
                }
                normalized.push((start, end));
            }
            selected = normalized;
        }
        let fallback_reason = if observed_ball_frames < MIN_DETECTIONS {
            Some("insufficient_ball_observations")
        } else if merged.is_empty() && !rejected_no_serve.is_empty() {
            Some("no_supported_opening_serve_flights")
        } else if merged.is_empty() {
            Some("no_reliable_moving_ball_intervals")
        } else {
            None
        };
        if fallback_reason.is_some() {
            selected.clear();
        }
        Ok(Self {
            schema: "volley-primary-rally-mask/1",
            source_frame_count: frames,
            min_trajectory_seconds: settings.min_trajectory_seconds,
            merge_gap_seconds: settings.merge_gap_seconds,
            camera_return_seconds: settings.camera_return_seconds,
            min_rally_seconds: crate::cpu_retrack::ball_track::MIN_RALLY_FRAMES as f64 / 30.0,
            stationary_ball_ms: settings.stationary_ball_ms,
            max_without_touch_frames: settings.max_without_touch_frames,
            padding_before_ms: settings.padding_before_ms,
            padding_after_ms: settings.padding_after_ms,
            rally_intervals,
            stationary_intervals: motion.stationary,
            unobserved_intervals: motion.unobserved,
            movement_filter_version: crate::cpu_retrack::ball_track::MOVEMENT_FILTER_VERSION,
            serve_flight_version: SERVE_FLIGHT_VERSION,
            serve_flight_geometry_available: serve_detector.is_some(),
            serve_candidates: launches,
            rejected_no_serve,
            gameplay_contact_filter_version: GAMEPLAY_CONTACT_FILTER_VERSION,
            minimum_gameplay_contacts: settings.min_touch_candidates as usize,
            gameplay_contact_filter_applied: false,
            gameplay_contact_counts: Vec::new(),
            rejected_insufficient_touches: Vec::new(),
            net_frames: Vec::new(),
            player_frames: Vec::new(),
            serve_launches,
            serve_contact_cutoffs,
            terminal_loss_intervals,
            touch_timeout_intervals,
            under_net_version: UNDER_NET_VERSION,
            under_net_intervals,
            ball_hold_version: BALL_HOLD_VERSION,
            ball_hold_intervals,
            context_seconds: CONTEXT_FRAMES as f64 / 30.0,
            observed_ball_frames,
            ball_stabilizer: RallyBallStabilizer {
                algorithm: BALL_STABILIZER_ALGORITHM_VERSION,
                settings: stabilizer_settings,
                continuity: trajectory.rally_continuity(&merged, stabilizer_settings)?,
            },
            detected,
            merged,
            selected,
            uncertain,
            fallback_reason,
        })
    }

    #[cfg(test)]
    pub fn included_frames(&self) -> u64 {
        PlayerScope::count(&self.selected)
    }
    #[cfg(test)]
    pub fn includes(&self, frame: u64) -> bool {
        PlayerScope::contains(&self.selected, frame)
    }
    #[cfg(test)]
    pub fn sampled_frames(&self, stride: usize) -> u64 {
        PlayerScope::samples(&self.selected, stride)
    }
}

#[derive(Deserialize)]
pub(super) struct PlayerScope {
    pub selected: Vec<(u64, u64)>,
    pub rally_intervals: Vec<(u64, u64)>,
}

impl PlayerScope {
    pub fn includes(&self, frame: u64) -> bool {
        Self::contains(&self.selected, frame)
    }
    pub fn sampled_frames(&self, stride: usize) -> u64 {
        Self::samples(&self.selected, stride)
    }
    fn contains(selected: &[(u64, u64)], frame: u64) -> bool {
        let index = selected.partition_point(|&(start, _)| start <= frame);
        index > 0 && frame <= selected[index - 1].1
    }

    fn samples(selected: &[(u64, u64)], stride: usize) -> u64 {
        let period = stride as u64;
        selected
            .iter()
            .map(|&(first, last)| (last / period + 1) - (first.saturating_add(period - 1) / period))
            .sum()
    }

    pub fn included_frames(&self) -> u64 {
        Self::count(&self.selected)
    }
    fn count(selected: &[(u64, u64)]) -> u64 {
        selected.iter().map(|&(start, end)| end - start + 1).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_strike_replaces_toss_without_swallowing_reception() {
        let launch = [
            Some([0.85, 0.86]),
            Some([0.84, 0.86]),
            Some([0.82, 0.77]),
            Some([0.80, 0.70]),
            Some([0.79, 0.63]),
            Some([0.78, 0.57]),
        ];
        assert_eq!(opening_strike(&launch, 0, 5, &[1]), 0);
        for delay in [4, 7] {
            let mut points = vec![Some([0.4, 0.2]); 45];
            for (i, p) in points.iter_mut().enumerate() {
                let t = (i as f64 - delay as f64).abs();
                *p = Some([0.4, 0.35 - t * 0.006]);
            }
            assert_eq!(opening_strike(&points, 0, 44, &[delay, 38]), delay);
            assert_eq!(opening_strike(&points, 0, 44, &[38]), 0);
            points[0] = Some([0.1, 0.35]);
            assert_eq!(opening_strike(&points, 0, 44, &[delay, 38]), 0);
            points.fill(Some([0.4, 0.2]));
            assert_eq!(opening_strike(&points, 0, 44, &[delay, 38]), 0);
        }
    }

    fn moving_samples(start: u64, end: u64) -> Vec<RawDetection> {
        (start..=end)
            .map(|frame| {
                let x = (0.2 + (frame - start) as f32 * 0.003).min(0.9);
                RawDetection {
                    frame_index: frame,
                    class_name: "ball",
                    score: 0.9,
                    bbox_xyxy_norm: [x - 0.005, 0.4, x + 0.005, 0.42],
                    query_index: None,
                    touch_probability: None,
                    head_point_norm: None,
                }
            })
            .collect()
    }

    #[test]
    fn calibrated_rally_requires_opening_flight_over_net() {
        let samples = moving_samples(80, 300);
        let settings = PrimaryRallySettings::default();
        let stabilizer = BallStabilizerSettings::default();
        let trajectory = RallyMask::stabilize(&samples, 400, stabilizer).unwrap();
        let court = CourtTransform::new([
            [0.090909, 1.072727],
            [0.406897, 0.282759],
            [0.655172, 0.282759],
            [0.745455, 1.072727],
        ])
        .unwrap()
        .with_net(Some([[0.32, 0.2813], [0.68, 0.2813]]))
        .unwrap();
        let RallyDetection { mask, .. } = RallyMask::detect(
            &trajectory,
            settings,
            stabilizer,
            Some(&court),
            (1920, 1080),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(
            mask.merged.is_empty(),
            "local motion must not become a rally: {:?}",
            mask.merged
        );
    }

    #[test]
    fn camera_return_renews_timeout_without_a_recorded_contact() {
        let mut trajectory = StabilizedBallMotion {
            points: vec![Some([0.3, 0.3]); 250],
            interpolated: vec![false; 250],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            observed_frames: 250,
            confidence_frames: 250,
        };
        for i in 0..=10 {
            trajectory.points[40 - i] = Some([i as f64 * 0.012, 0.3]);
            trajectory.points[100 + i] = Some([i as f64 * 0.012, 0.3]);
        }
        trajectory.points[41..59].fill(None);
        for i in 0..=15 {
            trajectory.points[59 + i] = Some([0.003 + i as f64 * 0.0038, 0.3]);
        }
        assert_eq!(touch_timeout_end(0, 170, &[98], 90, 60, &trajectory), None);
        trajectory.points[41..100].fill(None);
        assert_eq!(
            touch_timeout_end(0, 210, &[115, 180], 90, 60, &trajectory),
            None
        );
        trajectory.points[41..100].fill(Some([0.003, 0.3]));
        assert_eq!(
            touch_timeout_end(0, 210, &[115, 180], 90, 60, &trajectory),
            None
        );
        trajectory.points[41..101].fill(None);
        assert_eq!(
            touch_timeout_end(0, 210, &[115, 180], 90, 60, &trajectory),
            Some(40)
        );
        trajectory.points[41..].fill(None);
        assert_eq!(
            touch_timeout_end(0, 210, &[], 90, 60, &trajectory),
            Some(40)
        );
    }

    #[test]
    fn touch_timeout_ends_before_later_throw_and_keeps_last_visible_frame() {
        let mut trajectory = StabilizedBallMotion {
            points: vec![Some([0.5, 0.5]); 500],
            interpolated: vec![false; 500],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            observed_frames: 500,
            confidence_frames: 500,
        };
        trajectory.points[212..260].fill(None);
        assert_eq!(
            touch_timeout_end(30, 320, &[80, 120, 260], 90, 60, &trajectory),
            Some(210)
        );
        assert_eq!(
            touch_timeout_end(30, 320, &[80, 125, 260], 90, 60, &trajectory),
            Some(211)
        );
        assert_eq!(
            touch_timeout_end(30, 300, &[120, 210, 300], 90, 60, &trajectory),
            None
        );
        assert_eq!(
            touch_timeout_end(30, 220, &[80, 125], 120, 60, &trajectory),
            None
        );
        assert_eq!(touch_timeout_end(30, 120, &[], 90, 60, &trajectory), None);
    }

    #[test]
    fn primary_stabilizer_completes_two_frame_reversal_before_touch_detection() {
        let coords = [
            (1300, 660),
            (1330, 690),
            (1355, 725),
            (1380, 760),
            (1405, 800),
            (1430, 840),
            (1450, 880),
            (1470, 925),
            (1490, 970),
            (1510, 1020),
            (1530, 1070),
            (1550, 1125),
            (1570, 1180),
            (1580, 1230),
            (1580, 1270),
            (1590, 1285),
            (1610, 1300),
            (1615, 1300),
            (1625, 1310),
            (1640, 1340),
            (0, 0),
            (0, 0),
            (1450, 1060),
            (1420, 1030),
            (1390, 1000),
            (1380, 990),
            (1350, 965),
            (1345, 965),
            (1310, 950),
            (1280, 940),
            (1250, 935),
            (1220, 935),
            (1190, 940),
            (1160, 950),
            (1130, 965),
            (1100, 985),
        ];
        let samples = moving_samples(0, coords.len() as u64 - 1)
            .into_iter()
            .zip(coords)
            .filter_map(|(mut sample, (x, y))| {
                if x == 0 {
                    return None;
                }
                let (x, y) = (x as f32 / 2160., y as f32 / 3840.);
                sample.bbox_xyxy_norm = [x - 0.005, y - 0.005, x + 0.005, y + 0.005];
                Some(sample)
            })
            .collect::<Vec<_>>();
        let motion =
            RallyMask::stabilize(&samples, coords.len() as u64, Default::default()).unwrap();
        assert!(motion.points[20..22].iter().all(Option::is_some));
        assert!(motion.interpolated[20..22].iter().all(|v| *v));
        let impacts =
            crate::cpu_touches::trajectory_breaks(&motion, (2160, 3840), &AtomicBool::new(false))
                .unwrap();
        assert!(
            impacts
                .iter()
                .any(|b| b.frame == 19 && b.motion.angle > 150.),
            "{impacts:?}"
        );
    }

    #[test]
    fn primary_stabilizer_keeps_coherent_low_score_samples() {
        let samples = (0..20)
            .map(|frame| {
                let x = 0.25 + frame as f32 * 0.004;
                RawDetection {
                    frame_index: frame,
                    class_name: "ball",
                    score: if (8..=11).contains(&frame) { 0.32 } else { 0.7 },
                    bbox_xyxy_norm: [x - 0.005, 0.40, x + 0.005, 0.42],
                    query_index: None,
                    touch_probability: None,
                    head_point_norm: None,
                }
            })
            .collect::<Vec<_>>();
        let motion = RallyMask::stabilize(&samples, 20, BallStabilizerSettings::default()).unwrap();
        assert_eq!(motion.observed_frames, 20);
        assert!(!motion.interpolated[8..=11].iter().any(|&v| v));
    }

    #[test]
    fn primary_stabilizer_passes_competing_ball_candidates_to_the_flight_model() {
        let samples = (0..32)
            .flat_map(|frame| {
                let x = 0.25 + frame as f32 * 0.006;
                let ball = RawDetection {
                    frame_index: frame,
                    class_name: "ball",
                    score: 0.31,
                    bbox_xyxy_norm: [x - 0.005, 0.40, x + 0.005, 0.42],
                    query_index: None,
                    touch_probability: None,
                    head_point_norm: None,
                };
                let mut candidates = vec![ball];
                if (10..=20).contains(&frame) {
                    candidates.push(RawDetection {
                        score: 0.95,
                        bbox_xyxy_norm: [0.7, 0.6, 0.71, 0.61],
                        ..candidates[0].clone()
                    });
                }
                candidates
            })
            .collect::<Vec<_>>();
        let m = RallyMask::stabilize(&samples, 32, Default::default()).unwrap();
        assert_eq!(m.observed_frames, 32);
        assert!(m.points.iter().all(|p| p.is_some_and(|p| p[0] < 0.5)));
    }
    #[test]
    fn short_serve_and_ground_boundaries_require_three_gameplay_contacts() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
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
        let detector = ServeFlightDetector::new(&court).unwrap();
        let samples = (30..=220)
            .map(|frame| {
                let t = (frame - 30) as f64 / 30.;
                let [x, y] = if frame <= 70 {
                    project([9. - 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t])
                } else {
                    [
                        0.35 + (frame - 70) as f64 * 0.002,
                        0.55 + (frame - 70) as f64 * 0.001,
                    ]
                };
                RawDetection {
                    frame_index: frame,
                    class_name: "ball",
                    score: 0.9,
                    bbox_xyxy_norm: [
                        x as f32 - 0.005,
                        y as f32 - 0.005,
                        x as f32 + 0.005,
                        y as f32 + 0.005,
                    ],
                    query_index: None,
                    touch_probability: None,
                    head_point_norm: None,
                }
            })
            .collect::<Vec<_>>();
        let settings = PrimaryRallySettings::default();
        let stabilizer = BallStabilizerSettings::default();
        let motion = RallyMask::stabilize(&samples, 300, stabilizer).unwrap();
        let mask =
            RallyMask::from_stabilized(&motion, settings, stabilizer, Some(&detector), |_, _| {
                Ok(vec![100])
            })
            .unwrap();
        assert_eq!(mask.merged, vec![(30, 100)]);
        assert_eq!(mask.rally_intervals, vec![(15, 115)]);
        let no_serve =
            RallyMask::from_stabilized(&motion, settings, stabilizer, None, |_, _| Ok(vec![100]))
                .unwrap();
        assert!(no_serve.merged.is_empty());
        let final_motion = motion;
        let mut stages = Vec::new();
        let result = RallyMask::detect_continuous(
            None,
            &final_motion,
            settings,
            stabilizer,
            Some(&court),
            (1920, 1080),
            &AtomicBool::new(false),
            |name| {
                stages.push(name);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            &stages[..7],
            &[
                "Serve Detector",
                "Touch Detector",
                "Net Detector",
                "Sand Detector",
                "Under Net Detector",
                "Ball Hold Detector",
                "Rally Detector"
            ]
        );
        assert!(result.mask.merged.is_empty());
        assert_eq!(
            result.mask.fallback_reason,
            Some("insufficient_gameplay_contacts")
        );
        assert!(!result.mask.rejected_insufficient_touches.is_empty());
        assert_eq!(
            result.mask.rally_events(&result.contacts)["counts"]["serve_detector"],
            1
        );
        assert!(result.mask.selected.is_empty());

        for (touches, surfaces, expected_count) in [
            (vec![35, 75, 100], vec![100], 2),
            (vec![35, 75, 85, 100], vec![85, 100], 2),
            (vec![35, 75, 75, 100], vec![100], 2),
            (vec![35, 75, 85, 100, 120], vec![100], 3),
            (vec![35, 75, 85, 95, 100], vec![100], 4),
        ] {
            let mut mask = RallyMask::from_stabilized(
                &final_motion,
                settings,
                stabilizer,
                Some(&detector),
                |_, _| Ok(vec![100]),
            )
            .unwrap();
            mask.filter_minimum_gameplay_contacts(&touches, &surfaces, &final_motion, stabilizer)
                .unwrap();
            assert_eq!(
                mask.gameplay_contact_counts,
                vec![(30, 100, expected_count)]
            );
            let events = mask.rally_events(&[]);
            assert_eq!(
                events["intervals"].as_array().unwrap().len(),
                mask.merged.len()
            );
            if expected_count >= 3 {
                assert_eq!(
                    events["intervals"][0]["player_candidates"]
                        .as_array()
                        .unwrap()
                        .len()
                        + 1,
                    expected_count
                );
            }
            assert_eq!(mask.merged.is_empty(), expected_count < 3);
            assert_eq!(mask.rally_intervals.is_empty(), expected_count < 3);
        }
    }

    #[test]
    fn short_opening_high_flight_is_recovered_before_later_moving_segment() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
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
        let detector = ServeFlightDetector::new(&court).unwrap();
        let mut points = vec![None; 330];
        for (frame, point) in points.iter_mut().enumerate().take(91).skip(30) {
            let t = (frame - 30) as f64 / 30.;
            let projected = project([9. - 10. * t, 0., 2.2 + 9. * t - 4.905 * t * t]);
            *point = (projected[1] >= 0.).then_some(projected);
        }
        for (frame, point) in points.iter_mut().enumerate().take(161).skip(150) {
            let t = (frame - 150) as f64 / 30.;
            *point = Some(project([-9. + 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t]));
        }
        for (frame, point) in points.iter_mut().enumerate().take(291).skip(161) {
            let t = (frame - 150) as f64 / 30.;
            *point = Some(if frame <= 189 {
                project([-9. + 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t])
            } else {
                [0.35 + (frame - 190) as f64 * 0.002, 0.55]
            });
        }
        let motion = StabilizedBallMotion {
            observed_frames: points.iter().flatten().count(),
            confidence_frames: points.iter().flatten().count(),
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        };
        let mask = RallyMask::from_stabilized(
            &motion,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(vec![280]),
        )
        .unwrap();
        assert_eq!(mask.merged, vec![(30, 280)], "{mask:?}");
        assert_eq!(mask.rally_intervals, vec![(15, 295)]);
        assert!(mask.includes(30));
    }

    #[test]
    fn rally_padding_is_independent_and_clipped_without_merging() {
        assert_eq!(
            pad_rally_intervals(&[(80, 240), (500, 710)], 900, 500, 500),
            vec![(65, 255), (485, 725)]
        );
        assert_eq!(
            pad_rally_intervals(&[(4, 100), (110, 199)], 200, 1000, 500),
            vec![(0, 104), (105, 199)]
        );
        assert_eq!(
            pad_rally_intervals(&[(4, 100), (110, 199)], 200, 0, 500),
            vec![(4, 109), (110, 199)]
        );
        assert_eq!(pad_rally_intervals(&[(4, 100)], 200, 0, 0), vec![(4, 100)]);
        let mask = RallyMask::from_ball_samples(
            &moving_samples(80, 270),
            900,
            PrimaryRallySettings::default(),
        )
        .unwrap();
        assert_eq!(
            mask.rally_intervals,
            pad_rally_intervals(&mask.merged, 900, 500, 500)
        );
    }

    #[test]
    fn rally_detector_owns_ground_detection_and_preserves_movement_without_court() {
        let samples = moving_samples(80, 330);
        let settings = PrimaryRallySettings::default();
        let stabilizer = BallStabilizerSettings::default();
        let trajectory = RallyMask::stabilize(&samples, 900, stabilizer).unwrap();
        let baseline = RallyMask::from_ball_samples(&samples, 900, settings).unwrap();
        let cancel = AtomicBool::new(false);
        let RallyDetection {
            mask,
            contacts,
            impacts,
        } = RallyMask::detect(
            &trajectory,
            settings,
            stabilizer,
            None,
            (1920, 1080),
            &cancel,
        )
        .unwrap();
        assert!(contacts.is_empty());
        let published = RallyMask::detect_continuous(
            None,
            &trajectory,
            settings,
            stabilizer,
            None,
            (1920, 1080),
            &cancel,
            |_| Ok(()),
        )
        .unwrap()
        .mask;
        let replay = RallyMask::detect_continuous(
            Some(impacts.clone()),
            &trajectory,
            settings,
            stabilizer,
            None,
            (1920, 1080),
            &cancel,
            |stage| {
                assert_ne!(stage, "Touch Detector");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&published).unwrap(),
            serde_json::to_value(replay.mask).unwrap()
        );
        assert_eq!(published.merged, mask.merged);
        assert!(!published.merged.is_empty());
        assert_eq!(published.serve_launches.len(), published.merged.len());
        let expected =
            crate::cpu_touches::trajectory_breaks(&trajectory, (1920, 1080), &cancel).unwrap();
        assert_eq!(
            serde_json::to_value(impacts).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert_eq!(
            serde_json::to_value(mask).unwrap(),
            serde_json::to_value(baseline).unwrap()
        );
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            RallyMask::detect(
                &trajectory,
                settings,
                stabilizer,
                Some(&court),
                (1920, 1080),
                &cancelled
            )
            .unwrap_err(),
            "cancelled"
        );
    }

    #[test]
    fn rolling_contact_closes_primary_rally_at_impact_before_padding() {
        let mut points = vec![None; 400];
        for (frame, point) in points.iter_mut().enumerate().take(260).skip(60) {
            let travel = if frame < 160 { frame - 60 } else { 259 - frame };
            *point = Some([
                0.35 + travel as f64 * 0.003,
                0.20 + (frame as f64 - 250.0).max(0.0) * 0.005,
            ]);
        }
        for (frame, x, y) in [
            (260, 0.35, 0.25),
            (261, 0.35, 0.26),
            (262, 0.35, 0.27),
            (263, 0.35, 0.28),
            (264, 0.35, 0.295),
            (276, 0.358, 0.267),
            (277, 0.358, 0.267),
            (278, 0.360, 0.264),
            (283, 0.362, 0.243),
            (284, 0.368, 0.240),
        ] {
            points[frame] = Some([x, y]);
        }
        for (frame, point) in points.iter_mut().enumerate().take(340).skip(285) {
            *point = Some([0.368 + (frame - 284) as f64 * 0.004, 0.240]);
        }
        let trajectory = StabilizedBallMotion {
            observed_frames: points.iter().filter(|p| p.is_some()).count(),
            confidence_frames: points.iter().filter(|p| p.is_some()).count(),
            interpolated: vec![false; points.len()],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            points,
        };
        let court = CourtTransform::new([[0.06, 1.02], [0.34, 0.294], [0.60, 0.288], [0.89, 1.03]])
            .unwrap();
        let RallyDetection {
            mask,
            contacts,
            impacts,
        } = RallyMask::detect(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&court),
            (3840, 2160),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut counts = Vec::new();
        let expected = crate::cpu_touches::trajectory_breaks_report(
            &trajectory,
            (3840, 2160),
            &AtomicBool::new(false),
            |count| {
                counts.push(count);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(counts.first(), Some(&0));
        assert_eq!(counts.last(), Some(&(expected.len() as u64)));
        assert!(counts.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(counts.len() >= 3);
        assert_eq!(
            impacts
                .iter()
                .map(|impact| impact.frame)
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|impact| impact.frame)
                .collect::<Vec<_>>()
        );
        let impact = contacts
            .iter()
            .find(|c| (264..=266).contains(&c.frame))
            .unwrap_or_else(|| {
                panic!("rolling ground contact; contacts={contacts:?}, mask={mask:?}")
            });
        assert_eq!(mask.merged.len(), 1);
        assert_eq!(mask.merged[0].1, impact.frame);
        assert_eq!(mask.rally_intervals[0].1, impact.frame + 15);
    }

    #[test]
    fn recovered_high_flight_remains_subject_to_ground_boundary() {
        let mut points = vec![None; 330];
        for (frame, point) in points.iter_mut().enumerate().take(200).skip(20) {
            let y = if frame < 185 {
                0.4
            } else {
                0.4 - (frame - 184) as f64 * 0.026
            };
            *point = Some([0.2 + (frame - 20) as f64 * 0.002, y]);
        }
        for (frame, point) in points.iter_mut().enumerate().take(244).skip(230) {
            *point = Some([
                0.59 + (frame - 230) as f64 * 0.001,
                0.02 + (frame - 230) as f64 * 0.02,
            ]);
        }
        let trajectory = StabilizedBallMotion {
            observed_frames: points.iter().filter(|p| p.is_some()).count(),
            confidence_frames: points.iter().filter(|p| p.is_some()).count(),
            interpolated: vec![false; points.len()],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            points,
        };
        let mask = RallyMask::from_stabilized(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            None,
            |_, preliminary| {
                assert_eq!(preliminary, &[(20, 243)]);
                Ok(vec![239])
            },
        )
        .unwrap();
        assert_eq!(mask.merged, vec![(20, 239)]);
        assert_eq!(mask.rally_intervals, vec![(5, 254)]);
        assert!(mask.includes(239));
    }

    #[test]
    fn first_ground_contact_ends_rally_without_reopening_on_bounce() {
        let mut samples = moving_samples(80, 330);
        samples.extend(moving_samples(500, 710));
        let baseline =
            RallyMask::from_ball_samples(&samples, 900, PrimaryRallySettings::default()).unwrap();
        let (mask, _) = RallyMask::with_ball_stabilizer(
            &samples,
            900,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            |_, preliminary| {
                assert_eq!(preliminary, baseline.merged.as_slice());
                Ok(vec![240, 255])
            },
        )
        .unwrap();
        assert_eq!(mask.merged, vec![(80, 240), (500, 710)]);
    }

    #[test]
    fn ground_closed_rally_can_keep_short_deficit_from_configured_preroll() {
        let samples = moving_samples(80, 330);
        for (before_ms, expected) in [(500, vec![(80, 224)]), (0, vec![])] {
            let settings = PrimaryRallySettings {
                padding_before_ms: before_ms,
                ..PrimaryRallySettings::default()
            };
            let (mask, _) = RallyMask::with_ball_stabilizer(
                &samples,
                900,
                settings,
                BallStabilizerSettings::default(),
                |_, preliminary| {
                    assert_eq!(preliminary, &[(80, 321)]);
                    Ok(vec![224])
                },
            )
            .unwrap();
            assert_eq!(mask.merged, expected);
            if before_ms != 0 {
                assert_eq!(mask.rally_intervals, vec![(65, 239)]);
            }
        }
        let (mask, _) = RallyMask::with_ball_stabilizer(
            &samples,
            900,
            PrimaryRallySettings {
                padding_before_ms: 60_000,
                ..PrimaryRallySettings::default()
            },
            BallStabilizerSettings::default(),
            |_, _| Ok(vec![180]),
        )
        .unwrap();
        assert!(mask.merged.is_empty());
    }

    #[test]
    fn floor_contact_prevents_merging_distinct_flights_across_short_gap() {
        let mut samples = moving_samples(80, 280);
        samples.extend(moving_samples(315, 520));
        let baseline =
            RallyMask::from_ball_samples(&samples, 900, PrimaryRallySettings::default()).unwrap();
        assert_eq!(baseline.merged.len(), 1);
        let (mask, _) = RallyMask::with_ball_stabilizer(
            &samples,
            900,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            |_, preliminary| {
                assert_eq!(preliminary, baseline.merged.as_slice());
                Ok(vec![255, 270])
            },
        )
        .unwrap();
        assert_eq!(mask.merged, vec![(80, 255), (315, 520)]);
    }

    #[test]
    fn detector_fixes_publishable_bounds_before_replay() {
        let settings = BallStabilizerSettings::default();
        let trajectory = RallyMask::stabilize(&moving_samples(60, 250), 260, settings).unwrap();
        let result = RallyMask::detect_continuous(
            None,
            &trajectory,
            PrimaryRallySettings::default(),
            settings,
            None,
            (1920, 1080),
            &AtomicBool::new(false),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(result.mask.merged, vec![(60, 250)]);
        assert_eq!(result.mask.rally_intervals, vec![(45, 251)]);
    }

    #[test]
    fn rally_detection_preserves_canonical_gaps_inside_and_between_rallies() {
        let mut samples = moving_samples(60, 250);
        samples.retain(|sample| !(130..155).contains(&sample.frame_index));
        samples.extend(moving_samples(450, 660));
        let settings = BallStabilizerSettings::default();
        let trajectory = RallyMask::stabilize(&samples, 900, settings).unwrap();
        assert!(trajectory.points[130..155].iter().all(Option::is_none));
        let result = RallyMask::detect_continuous(
            None,
            &trajectory,
            PrimaryRallySettings::default(),
            settings,
            None,
            (1920, 1080),
            &AtomicBool::new(false),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(result.mask.merged, vec![(60, 250), (450, 660)]);
        assert_eq!(result.mask.ball_stabilizer.continuity.internal_gap_count, 1);
        assert!(trajectory.points[130..155].iter().all(Option::is_none));
        assert!(trajectory.interpolated[130..155].iter().all(|&v| !v));
        assert!(trajectory.points[251..450].iter().all(Option::is_none));
    }

    #[test]
    fn missing_ball_does_not_select_full_video() {
        let mask = RallyMask::from_ball_samples(&[], 600, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.fallback_reason, Some("insufficient_ball_observations"));
        assert_eq!(mask.included_frames(), 0);
        assert!(!mask.includes(599));
        assert!(!mask.includes(600));
    }

    #[test]
    fn moving_ball_selects_padded_intervals_without_changing_detected_bounds() {
        let samples = moving_samples(80, 270);
        let mask =
            RallyMask::from_ball_samples(&samples, 900, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.fallback_reason, None);
        assert_eq!(mask.detected.len(), 1);
        let (start, end) = mask.detected[0];
        assert!(start >= 80 && end <= 270);
        assert!(mask.includes(start));
        assert!(mask.includes(end));
        assert!(mask.includes(start.saturating_sub(20)));
        assert!(!mask.includes(899));
        assert!(!mask.includes(start.saturating_sub(70)));
    }

    #[test]
    fn primary_rally_mask_records_the_stabilizer_used_to_select_player_frames() {
        let mask = RallyMask::from_ball_samples(
            &moving_samples(80, 270),
            900,
            PrimaryRallySettings::default(),
        )
        .unwrap();
        let saved = serde_json::to_value(mask).unwrap();
        assert_eq!(
            saved["ball_stabilizer"]["algorithm"],
            volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
        );
    }

    #[test]
    fn separate_play_intervals_leave_long_pauses_outside_gpu_person_scope() {
        let mut samples = moving_samples(60, 250);
        samples.extend(moving_samples(450, 660));
        let mask =
            RallyMask::from_ball_samples(&samples, 900, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.detected.len(), 2);
        assert_eq!(mask.merged.len(), 2);
        assert!(mask.includes(100));
        assert!(mask.includes(500));
        assert!(!mask.includes(300));
        assert!(mask.included_frames() < 600);
        let sampled = (0..900)
            .filter(|frame| frame % 3 == 0 && mask.includes(*frame))
            .count() as u64;
        assert_eq!(mask.sampled_frames(3), sampled);
        assert_eq!(mask.context_seconds, 1.0);
    }

    #[test]
    fn merging_is_strictly_less_than_four_seconds() {
        assert_eq!(
            merge_rally_intervals(&[(30, 100), (221, 300)], 4.0),
            vec![(30, 100), (221, 300)]
        );
        assert_eq!(
            merge_rally_intervals(&[(30, 100), (220, 300)], 4.0),
            vec![(30, 300)]
        );
        assert_eq!(
            merge_rally_intervals(&[(30, 100), (101, 200)], 4.0),
            vec![(30, 200)]
        );
    }

    #[test]
    fn primary_mask_uses_its_own_thresholds_and_saves_them() {
        let samples = moving_samples(60, 235);
        let defaults =
            RallyMask::from_ball_samples(&samples, 450, PrimaryRallySettings::default()).unwrap();
        assert_eq!(defaults.detected.len(), 1);
        let tuned = PrimaryRallySettings {
            min_trajectory_seconds: 7.0,
            merge_gap_seconds: 1.0,
            camera_return_seconds: 1.2,
            ..PrimaryRallySettings::default()
        };
        let mask = RallyMask::from_ball_samples(&samples, 450, tuned).unwrap();
        assert!(mask.detected.is_empty());
        assert_eq!(
            mask.fallback_reason,
            Some("no_reliable_moving_ball_intervals")
        );
        let serialized = serde_json::to_value(&mask).unwrap();
        assert_eq!(serialized["min_trajectory_seconds"], 7.0);
        assert_eq!(serialized["merge_gap_seconds"], 1.0);
        assert_eq!(serialized["camera_return_seconds"], 1.2);
        assert_eq!(serialized["stationary_ball_ms"], 1000);
        assert_eq!(
            merge_rally_intervals(&[(30, 100), (175, 245)], 1.0).len(),
            2,
        );
        assert_eq!(
            merge_rally_intervals(&[(30, 100), (175, 245)], 4.0).len(),
            1,
        );
        for seconds in [f64::NAN, f64::INFINITY, 0.0, 121.0] {
            assert!(PrimaryRallySettings {
                min_trajectory_seconds: seconds,
                ..PrimaryRallySettings::default()
            }
            .validate()
            .is_err());
        }
    }

    #[test]
    fn short_ambiguous_flight_is_scanned_but_not_confirmed_as_rally() {
        let mut samples = moving_samples(70, 270);
        samples.extend(moving_samples(580, 605));
        let mask =
            RallyMask::from_ball_samples(&samples, 1000, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.detected.len(), 1);
        assert!(mask
            .uncertain
            .iter()
            .any(|&(start, end)| start <= 590 && end >= 590));
        assert!(mask.includes(590));
        assert!(!mask.includes(940));
    }

    #[test]
    fn long_unobserved_gap_splits_rallies_instead_of_adding_a_false_continuation() {
        let mut samples = moving_samples(120, 305);
        samples.extend(moving_samples(415, 610));
        let mask =
            RallyMask::from_ball_samples(&samples, 800, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.detected.len(), 2, "{:?}", mask.detected);
        assert_eq!(mask.merged.len(), 2, "{:?}", mask.merged);
        assert!(mask.merged[0].1 < 360 && mask.merged[1].0 > 360);
        assert!(mask
            .unobserved_intervals
            .iter()
            .any(|&(a, b)| a <= 306 && b >= 414));
        let allowed = RallyMask::from_ball_samples(
            &samples,
            800,
            PrimaryRallySettings {
                stationary_ball_ms: 4000,
                ..PrimaryRallySettings::default()
            },
        )
        .unwrap();
        assert_eq!(allowed.merged.len(), 1);
    }

    #[test]
    fn terminal_loss_does_not_merge_unrelated_motion_after_two_seconds() {
        let mut samples = moving_samples(100, 300);
        samples.extend(moving_samples(370, 570));
        let mask =
            RallyMask::from_ball_samples(&samples, 800, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.merged.len(), 2, "{:?}", mask.merged);
        assert!(mask
            .unobserved_intervals
            .iter()
            .any(|&(a, b)| a == 301 && b == 369));
    }

    #[test]
    fn calibrated_short_flight_with_terminal_loss_keeps_provisional_rally() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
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
        let detector = ServeFlightDetector::new(&court).unwrap();
        let mut points = vec![None; 300];
        for (frame, point) in points.iter_mut().enumerate().take(163).skip(30) {
            let t = (frame - 30) as f64 / 30.;
            *point = Some(if frame <= 70 {
                project([9. - 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t])
            } else {
                [
                    0.35 + (frame - 70) as f64 * 0.003,
                    0.55 + (frame - 70) as f64 * 0.001,
                ]
            });
        }
        let trajectory = StabilizedBallMotion {
            observed_frames: 133,
            confidence_frames: 133,
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        };
        let mask = RallyMask::from_stabilized(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(mask.merged, vec![(30, 162)]);
        let timeout = RallyMask::from_stabilized_with_contacts(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            Some(Vec::new()),
            &mut |_| Ok(()),
            |_, _, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(timeout.merged, vec![(30, 120)]);
        assert_eq!(timeout.touch_timeout_intervals, vec![(30, 120)]);
        assert_eq!(timeout.rally_intervals[0].1, 120);
        assert!(timeout.terminal_loss_intervals.is_empty());
    }

    #[test]
    fn under_net_crossing_ends_confirmed_rally_without_postroll() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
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
        let detector = ServeFlightDetector::new(&court).unwrap();
        let mut points = vec![None; 360];
        for (frame, point) in points.iter_mut().enumerate().take(241).skip(30) {
            *point = Some(match frame {
                30..=70 => {
                    let t = (frame - 30) as f64 / 30.;
                    project([9. - 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t])
                }
                150..=171 => {
                    let t = (frame - 150) as f64 / 30.;
                    project([-3. + 6. * t, 0., 0.8 + 2.4 * t - 4.905 * t * t])
                }
                _ => [
                    0.32 + (frame - 70) as f64 * 0.002,
                    0.56 + (frame - 70) as f64 * 0.0007,
                ],
            });
        }
        let trajectory = StabilizedBallMotion {
            observed_frames: 211,
            confidence_frames: 211,
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        };
        let mask = RallyMask::from_stabilized_with_contacts(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            Some(vec![90, 150, 195]),
            &mut |_| Ok(()),
            |_, _, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(mask.merged.len(), 1);
        let end = mask.merged[0].1;
        assert!((164..=166).contains(&end), "{:?}", mask.merged);
        assert_eq!(mask.under_net_intervals, mask.merged);
        assert_eq!(mask.rally_events(&[])["counts"]["under_net_detector"], 1);
        assert_eq!(mask.rally_events(&[])["counts"]["ball_hold_detector"], 0);
        assert_eq!(mask.rally_intervals[0].1, end);
        assert!(mask.touch_timeout_intervals.is_empty());
        assert!(mask.terminal_loss_intervals.is_empty());
        let floor = RallyMask::from_stabilized(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(vec![145]),
        )
        .unwrap();
        assert_eq!(floor.merged[0].1, 145);
        assert!(floor.under_net_intervals.is_empty());
        let mut recovered = trajectory.clone();
        recovered.interpolated[150..=171].fill(true);
        recovered.observed_frames -= 22;
        let recovered_mask = RallyMask::from_stabilized_with_contacts(
            &recovered,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            Some(vec![90, 150, 195]),
            &mut |_| Ok(()),
            |_, _, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(recovered_mask.under_net_intervals, mask.under_net_intervals);
        assert_eq!(recovered_mask.rally_intervals, mask.rally_intervals);
        let mut short = trajectory;
        short.points.truncate(180);
        short.points[172..].fill(None);
        short.interpolated.truncate(180);
        short.observed_frames = 142;
        short.confidence_frames = 142;
        let short_mask = RallyMask::from_stabilized(
            &short,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(short_mask.under_net_intervals, mask.under_net_intervals);
        assert_eq!(short_mask.rally_intervals[0].1, end);
    }

    #[test]
    fn observed_ball_hold_ends_rally_at_catch_and_excludes_later_throw() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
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
        let detector = ServeFlightDetector::new(&court).unwrap();
        let incoming = |t: f64| project([-3. + 1.5 * t, 0.3 * t, 2.9 - 4.905 * t * t]);
        let caught = incoming(0.6);
        let mut points = vec![None; 360];
        for (frame, point) in points.iter_mut().enumerate().take(241).skip(30) {
            *point = Some(match frame {
                30..=70 => {
                    let t = (frame - 30) as f64 / 30.;
                    project([9. - 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t])
                }
                120..=137 => incoming((frame - 120) as f64 / 30.),
                138..=154 => caught,
                155..=184 => {
                    let t = (frame - 155) as f64 / 30.;
                    project([-2.1 + 6. * t, 0.18, 1.1342 + 6. * t - 4.905 * t * t])
                }
                _ => [
                    0.32 + (frame - 70) as f64 * 0.002,
                    0.56 + (frame - 70) as f64 * 0.0007,
                ],
            });
        }
        let mut trajectory = StabilizedBallMotion {
            observed_frames: 211,
            confidence_frames: 211,
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        };
        let mask = RallyMask::from_stabilized_with_contacts(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            Some(vec![90, 120, 155, 195]),
            &mut |_| Ok(()),
            |_, _, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(mask.merged.len(), 1);
        let end = mask.merged[0].1;
        assert!((137..=139).contains(&end), "{:?}", mask.merged);
        assert_eq!(mask.ball_hold_intervals, mask.merged);
        assert_eq!(mask.rally_events(&[])["counts"]["ball_hold_detector"], 1);
        assert_eq!(mask.rally_intervals[0].1, end);
        assert!(mask.terminal_loss_intervals.is_empty());
        assert!(mask.under_net_intervals.is_empty());
        let serialized = serde_json::to_value(&mask).unwrap();
        assert_eq!(serialized["ball_hold_version"], BALL_HOLD_VERSION);
        let floor = RallyMask::from_stabilized(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(vec![125]),
        )
        .unwrap();
        assert_eq!(floor.merged[0].1, 125);
        assert!(floor.ball_hold_intervals.is_empty());
        let timeout = RallyMask::from_stabilized_with_contacts(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            Some(Vec::new()),
            &mut |_| Ok(()),
            |_, _, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(timeout.merged[0].1, 120);
        assert!(timeout.ball_hold_intervals.is_empty());
        let mut short = trajectory.clone();
        short.points.truncate(180);
        short.points[155..].fill(None);
        short.interpolated.truncate(180);
        short.observed_frames = 125;
        short.confidence_frames = 125;
        let short_mask = RallyMask::from_stabilized(
            &short,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(short_mask.ball_hold_intervals, mask.ball_hold_intervals);
        trajectory.interpolated[139..=154].fill(true);
        let ambiguous = RallyMask::from_stabilized(
            &trajectory,
            PrimaryRallySettings::default(),
            BallStabilizerSettings::default(),
            Some(&detector),
            |_, _| Ok(Vec::new()),
        )
        .unwrap();
        assert_eq!(ambiguous.ball_hold_intervals, mask.ball_hold_intervals);
    }

    #[test]
    fn short_occlusion_can_still_merge_segments_of_one_rally() {
        let mut samples = moving_samples(120, 305);
        samples.extend(moving_samples(350, 550));
        let mask =
            RallyMask::from_ball_samples(&samples, 800, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.detected.len(), 2, "{:?}", mask.detected);
        assert_eq!(mask.merged.len(), 1, "{:?}", mask.merged);
        assert!(!mask
            .unobserved_intervals
            .iter()
            .any(|&(start, end)| start <= 349 && end >= 306));
    }

    #[test]
    fn a_held_ball_splits_rallies_despite_the_four_second_merge_gap() {
        let mut samples = moving_samples(100, 285);
        samples.extend((286..=332).map(|frame| RawDetection {
            frame_index: frame,
            class_name: "ball",
            score: 0.95,
            bbox_xyxy_norm: [
                0.49 + (frame % 3) as f32 * 0.002,
                0.4,
                0.50 + (frame % 3) as f32 * 0.002,
                0.42,
            ],
            query_index: None,
            touch_probability: None,
            head_point_norm: None,
        }));
        samples.extend(moving_samples(334, 560));
        let mask =
            RallyMask::from_ball_samples(&samples, 680, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.detected.len(), 2, "{:?}", mask.detected);
        assert_eq!(mask.merged.len(), 2, "{:?}", mask.merged);
        assert!(mask.merged[0].1 < 332 && mask.merged[1].0 > 332);
        assert!(mask
            .stationary_intervals
            .iter()
            .any(|&(start, end)| start <= 305 && end >= 325));
    }

    #[test]
    fn pre_serve_hand_hold_is_not_part_of_the_rally() {
        let mut samples = moving_samples(20, 52);
        samples.extend((53..=235).map(|frame| RawDetection {
            frame_index: frame,
            class_name: "ball",
            score: 0.96,
            bbox_xyxy_norm: [0.35, 0.48, 0.36, 0.49],
            query_index: None,
            touch_probability: None,
            head_point_norm: None,
        }));
        samples.extend(moving_samples(236, 435));
        let mask =
            RallyMask::from_ball_samples(&samples, 510, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.merged.len(), 1, "{:?}", mask.merged);
        assert!(mask.merged[0].0 >= 230, "{:?}", mask.merged);
    }

    #[test]
    fn brief_ball_apex_does_not_end_a_rally() {
        let mut samples = moving_samples(80, 178);
        samples.extend((179..=188).map(|frame| RawDetection {
            frame_index: frame,
            class_name: "ball",
            score: 0.93,
            bbox_xyxy_norm: [0.495, 0.4, 0.505, 0.42],
            query_index: None,
            touch_probability: None,
            head_point_norm: None,
        }));
        let mut second = moving_samples(189, 290);
        for item in &mut second {
            let offset = (item.frame_index - 189) as f32 * 0.003;
            item.bbox_xyxy_norm = [0.495 + offset, 0.4, 0.505 + offset, 0.42];
        }
        samples.extend(second);
        let mask =
            RallyMask::from_ball_samples(&samples, 380, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.merged.len(), 1, "{:?}", mask.merged);
        assert!(!mask
            .stationary_intervals
            .iter()
            .any(|&(start, end)| start <= 188 && end >= 179));
    }

    #[test]
    fn default_stillness_is_versioned_and_tunable() {
        let mut points = vec![None; 650];
        for (i, slot) in points.iter_mut().enumerate().take(220).skip(30) {
            *slot = Some([0.18 + (i - 30) as f64 * 0.003, 0.4]);
        }
        for (i, slot) in points.iter_mut().enumerate().take(250).skip(220) {
            if i % 11 != 0 {
                *slot = Some([0.56 + (i % 4) as f64 * 0.002, 0.41]);
            }
        }
        for (i, slot) in points.iter_mut().enumerate().take(480).skip(251) {
            *slot = Some([0.12 + (i - 251) as f64 * 0.003, 0.4]);
        }
        let strict =
            crate::cpu_retrack::ball_track::analyze_moving_ball(&points, 1.5, 4.0, 1000).unwrap();
        let sensitive =
            crate::cpu_retrack::ball_track::analyze_moving_ball(&points, 1.5, 4.0, 600).unwrap();
        assert!(sensitive
            .stationary
            .iter()
            .any(|&(s, e)| s <= 225 && e >= 243));
        assert_eq!(sensitive.merged.len(), 2, "{:?}", sensitive.merged);
        assert!(strict.stationary.is_empty());
        for bad in [0, 199, 10_001] {
            assert!(PrimaryRallySettings {
                stationary_ball_ms: bad,
                ..PrimaryRallySettings::default()
            }
            .validate()
            .is_err());
        }
    }

    #[test]
    fn short_ball_pass_at_54_seconds_is_not_a_rally() {
        let mut samples = moving_samples(1620, 1710);
        samples.extend(moving_samples(1890, 2100));
        let mask =
            RallyMask::from_ball_samples(&samples, 2400, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.fallback_reason, None);
        assert_eq!(mask.merged.len(), 1, "{:?}", mask.merged);
        assert!(mask.merged[0].0 >= 1800, "{:?}", mask.merged);
        assert_eq!(
            serde_json::to_value(&mask).unwrap()["min_rally_seconds"],
            5.0
        );
    }

    #[test]
    #[ignore = "read-only saved VBallNet evidence: set VOLLEY_RALLY_RAW, VOLLEY_RALLY_FRAMES, VOLLEY_RALLY_SPLIT_FRAMES"]
    fn readonly_saved_ball_evidence_does_not_bridge_confirmed_pause() {
        use std::io::BufRead;
        let path = std::env::var("VOLLEY_RALLY_RAW").unwrap();
        let frames: u64 = std::env::var("VOLLEY_RALLY_FRAMES")
            .unwrap()
            .parse()
            .unwrap();
        let bounds = std::env::var("VOLLEY_RALLY_SPLIT_FRAMES").unwrap();
        let bounds: Vec<u64> = bounds.split(',').map(|v| v.parse().unwrap()).collect();
        assert_eq!(bounds.len(), 2);
        assert!(bounds[0] < bounds[1]);
        let input = std::io::BufReader::new(std::fs::File::open(path).unwrap());
        let mut samples = Vec::new();
        for line in input.lines() {
            let row: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            for item in row["raw_detections"].as_array().unwrap() {
                if item["class_name"] != "ball" {
                    continue;
                }
                samples.push(RawDetection {
                    frame_index: item["frame_index"].as_u64().unwrap(),
                    class_name: "ball",
                    score: item["score"].as_f64().unwrap() as f32,
                    bbox_xyxy_norm: serde_json::from_value(item["bbox_xyxy_norm"].clone()).unwrap(),
                    query_index: None,
                    touch_probability: None,
                    head_point_norm: None,
                });
            }
        }
        let mask = RallyMask::from_ball_samples(&samples, frames, PrimaryRallySettings::default())
            .unwrap();
        eprintln!(
            "saved-readonly: ball={} detected={} merged={} stationary={} unobserved={}",
            mask.observed_ball_frames,
            mask.detected.len(),
            mask.merged.len(),
            mask.stationary_intervals.len(),
            mask.unobserved_intervals.len(),
        );
        assert!(mask
            .detected
            .iter()
            .any(|&(start, end)| start <= bounds[0] && bounds[0] <= end));
        assert!(mask
            .detected
            .iter()
            .any(|&(start, end)| start <= bounds[1] && bounds[1] <= end));
        assert!(
            mask.merged
                .iter()
                .all(|&(start, end)| start > bounds[0] || end < bounds[1]),
            "unobserved pause merged into a rally: {:?}",
            mask.merged
                .iter()
                .filter(|&&(start, end)| start <= bounds[1] && end >= bounds[0])
                .collect::<Vec<_>>()
        );
    }

    #[test]
    #[ignore = "read-only replay from saved VBallNet evidence"]
    fn readonly_saved_primary_rally_replay() {
        use std::io::BufRead;
        let folder = std::path::PathBuf::from(std::env::var("VOLLEY_RALLY_EVIDENCE").unwrap());
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(folder.join("manifest.json")).unwrap()).unwrap();
        let raw = std::fs::read(folder.join("detections.jsonl")).unwrap();
        use sha2::{Digest, Sha256};
        assert_eq!(
            format!("{:x}", Sha256::digest(&raw)),
            manifest["sha256"].as_str().unwrap()
        );
        let frames = manifest["decoded_frames"].as_u64().unwrap();
        let source = &manifest["original_source"]["video"];
        let dimensions = (
            source["width"].as_u64().unwrap() as u32,
            source["height"].as_u64().unwrap() as u32,
        );
        let edit: serde_json::Value = serde_json::from_slice(
            &std::fs::read(std::env::var("VOLLEY_RALLY_COURT").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(edit["video"], manifest["video"]);
        assert_eq!(edit["project_id"], manifest["project_id"]);
        let court = CourtTransform::new(serde_json::from_value(edit["court"].clone()).unwrap())
            .unwrap()
            .with_net(serde_json::from_value(edit["net"].clone()).unwrap())
            .unwrap();
        let mut samples = Vec::new();
        for line in raw.lines() {
            let row: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            for item in row["raw_detections"].as_array().unwrap() {
                if item["class_name"] == "ball" {
                    samples.push(RawDetection {
                        frame_index: item["frame_index"].as_u64().unwrap(),
                        class_name: "ball",
                        score: item["score"].as_f64().unwrap() as f32,
                        bbox_xyxy_norm: serde_json::from_value(item["bbox_xyxy_norm"].clone())
                            .unwrap(),
                        query_index: None,
                        touch_probability: None,
                        head_point_norm: None,
                    });
                }
            }
        }
        let stabilizer = BallStabilizerSettings::default();
        let trajectory = RallyMask::stabilize(&samples, frames, stabilizer).unwrap();
        let RallyDetection {
            mask,
            contacts,
            impacts,
        } = RallyMask::detect_continuous(
            None,
            &trajectory,
            PrimaryRallySettings::default(),
            stabilizer,
            Some(&court),
            dimensions,
            &AtomicBool::new(false),
            |_| Ok(()),
        )
        .unwrap();
        let events = mask.rally_events(&contacts);
        let rows = events["intervals"].as_array().unwrap();
        assert_eq!(rows.len(), mask.merged.len());
        assert_eq!(
            events["counts"]["serve_detector"],
            mask.serve_candidates.len()
        );
        assert!(mask.serve_candidates.len() >= rows.len());
        if let Ok(expected) = std::env::var("VOLLEY_RALLY_SERVE_FRAMES") {
            for frame in expected
                .split(',')
                .map(|s| s.trim().parse::<u64>().unwrap())
            {
                let found = mask
                    .serve_candidates
                    .iter()
                    .filter(|&&f| f.abs_diff(frame) <= 30)
                    .count();
                assert_eq!(found, 1, "Expected one serve within one second of {frame}");
            }
        }
        for (row, &(start, end)) in rows.iter().zip(&mask.merged) {
            assert_eq!(
                row["player_candidates"].as_array().unwrap().len() + 1,
                mask.gameplay_contact_counts
                    .iter()
                    .find(|&&(a, b, _)| (a, b) == (start, end))
                    .unwrap()
                    .2
            );
            assert_eq!(row["start"], start);
            assert_eq!(row["end"], end);
            assert!((start..=end).contains(&row["serve_candidate"].as_u64().unwrap()));
            for key in ["player_candidates", "net", "sand"] {
                assert!(row[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|f| (start..=end).contains(&f.as_u64().unwrap())));
            }
        }
        println!("RALLY_EVENTS {events}");
        if let Ok(reference) = std::env::var("VOLLEY_RALLY_REFERENCE") {
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
            assert_eq!(saved["original_source"], manifest["original_source"]);
            let expected: Vec<(u64, u64)> =
                serde_json::from_value(saved["mask"]["merged"].clone()).unwrap();
            assert_eq!(expected.len(), mask.merged.len());
            for (&(a, b), &(c, d)) in expected.iter().zip(&mask.merged) {
                println!("RALLY_DELTA {a} {b} {c} {d}");
                assert!(a.abs_diff(c) <= 15 && b.abs_diff(d) <= 30);
            }
        }
        if let Ok(frame) = std::env::var("VOLLEY_RALLY_TOUCH_FRAME") {
            let frame: u64 = frame.parse().unwrap();
            let impact = impacts
                .iter()
                .find(|impact| impact.frame.abs_diff(frame as i64) <= 2)
                .expect("Expected trajectory impact near requested frame");
            assert!(mask
                .merged
                .iter()
                .any(|&(start, end)| start <= impact.frame as u64 && impact.frame as u64 <= end));
            assert!(!contacts
                .iter()
                .any(|contact| contact.frame.abs_diff(impact.frame as u64) <= 2));
            println!("REPLAY_TOUCH {}", serde_json::to_string(impact).unwrap());
        }
        println!(
            "REPLAY_RESULT {}",
            serde_json::json!({
                "mask": mask,
                "ground_frames": contacts.iter().map(|contact| contact.frame).collect::<Vec<_>>(),
            })
        );
    }

    #[test]
    fn two_short_moving_segments_form_a_rally_when_merged_over_five_seconds() {
        let mut samples = moving_samples(100, 200);
        samples.extend(moving_samples(230, 340));
        let mask =
            RallyMask::from_ball_samples(&samples, 470, PrimaryRallySettings::default()).unwrap();
        assert_eq!(mask.merged.len(), 1, "{:?}", mask.merged);
        assert!(mask.merged[0].1 - mask.merged[0].0 + 1 >= 150);
    }

    #[test]
    fn stationary_ball_does_not_trigger_full_video_people_analysis() {
        let samples = (0..450)
            .map(|frame| RawDetection {
                frame_index: frame,
                class_name: "ball",
                score: 0.96,
                bbox_xyxy_norm: [0.35, 0.45, 0.36, 0.46],
                query_index: None,
                touch_probability: None,
                head_point_norm: None,
            })
            .collect::<Vec<_>>();
        let mask =
            RallyMask::from_ball_samples(&samples, 450, PrimaryRallySettings::default()).unwrap();
        assert_eq!(
            mask.fallback_reason,
            Some("no_reliable_moving_ball_intervals")
        );
        assert_eq!(mask.included_frames(), 0);
    }
}
