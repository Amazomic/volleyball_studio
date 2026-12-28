use crate::{
    ball_flight::{fit_projected_ballistic_flight, GRAVITY_HALF},
    ball_interpolation::StabilizedBallMotion,
    court_geometry::{CourtSide, CourtTransform},
};

pub const SERVE_FLIGHT_VERSION: &str = "opening_strike_v10";
const MIN_SERVICE_DEPTH: f64 = crate::court_geometry::COURT_LENGTH_M / 2.0 - 1.5;
const NET_HEIGHT_M: f64 = 2.43;
const MIN_ARC_NET_SPAN_RATIO: f64 = 0.6;

const QUIET_FRAMES: u64 = 5 * 30;

pub fn serve_candidates(
    trajectory: &StabilizedBallMotion,
    breaks: &[u64],
    calibrated: &[u64],
    detector: Option<&ServeFlightDetector>,
    stationary: &[(u64, u64)],
) -> Vec<u64> {
    let points = &trajectory.points;
    let active = breaks
        .iter()
        .copied()
        .filter(|&frame| {
            let i = frame as usize;
            let Some(&Some([x, y])) = points.get(i) else {
                return false;
            };
            if detector.is_some_and(|court| {
                points[i.saturating_sub(15)..(i + 16).min(points.len())]
                    .iter()
                    .flatten()
                    .all(|p| p[1] > court.net_top)
            }) {
                return false;
            }
            let distance = |p: [f64; 2]| (p[0] - x).hypot(p[1] - y);
            let incoming = points[..i]
                .iter()
                .rev()
                .take(15)
                .map_while(|p| *p)
                .map(distance)
                .fold(0.0, f64::max);
            let outgoing = points[i + 1..]
                .iter()
                .take(15)
                .map_while(|p| *p)
                .map(distance)
                .fold(0.0, f64::max);
            incoming.min(outgoing) >= 0.04 && incoming.max(outgoing) >= 0.1
        })
        .collect::<Vec<_>>();
    let quiet = |frame: u64| {
        let before = active.partition_point(|&f| f < frame);
        before == 0 || frame - active[before - 1] > QUIET_FRAMES
    };
    let mut launches = Vec::new();
    for &launch in calibrated {
        let i = active.partition_point(|&f| f < launch.saturating_sub(3));
        let frame = active
            .get(i)
            .copied()
            .filter(|&f| f <= launch)
            .unwrap_or(launch);
        if quiet(frame)
            && launches
                .last()
                .is_none_or(|&last| frame - last > QUIET_FRAMES)
        {
            launches.push(frame);
        }
    }
    let mut extra = Vec::new();
    let mut previous_motion = None;
    for (i, &point) in points.iter().enumerate() {
        let Some([x, y]) = point else { continue };
        let frame = i as u64;
        if previous_motion.is_some_and(|last| frame - last <= 45) {
            if i >= 6 && points[i - 6].is_some_and(|p| (p[0] - x).hypot(p[1] - y) >= 0.04) {
                previous_motion = Some(frame);
            }
            continue;
        }
        let idle = stationary.partition_point(|&(_, end)| end < frame);
        if stationary
            .get(idle)
            .is_some_and(|&(start, _)| start <= frame)
        {
            continue;
        }
        let mut apex = y;
        let flight = points[i..]
            .iter()
            .take(46)
            .map_while(|p| *p)
            .enumerate()
            .any(|(dt, p)| {
                apex = apex.min(p[1]);
                dt >= 14
                    && detector.is_none_or(|court| apex <= court.net_top)
                    && (p[0] - x).hypot(p[1] - y) >= 0.22
                    && (p[1] - y).abs() >= 0.04
            });
        if !flight {
            continue;
        }
        previous_motion = Some(frame);
        if detector.is_some_and(|court| !court.possible_service_origin([x, y], points[i + 10])) {
            continue;
        }
        let next = launches.partition_point(|&launch| launch < frame.saturating_sub(QUIET_FRAMES));
        if quiet(frame)
            && launches
                .get(next)
                .is_none_or(|&launch| launch > frame + QUIET_FRAMES)
            && extra.last().is_none_or(|&last| frame - last > QUIET_FRAMES)
        {
            extra.push(frame);
        }
    }
    launches.extend(extra);
    launches.sort_unstable();
    launches
}

pub struct ServeFlightDetector {
    projection: [[f64; 4]; 3],
    min_arc_length: f64,
    net_top: f64,
}

struct Flight {
    launch: u64,
    finish: u64,
    side: CourtSide,
    crossing: u64,
}

#[derive(Default)]
pub struct OpeningFlights {
    regular: Vec<Flight>,
    high: Vec<(usize, Flight)>,
}

impl OpeningFlights {
    pub fn select(&self, start: u64, end: u64, earliest: u64) -> Option<(u64, CourtSide, u64)> {
        let first = start.saturating_sub(150).max(earliest);
        let last = start.saturating_add(45).min(end.saturating_sub(24));
        let regular = self
            .regular
            .iter()
            .find(|f| f.launch >= first && f.launch <= last && f.finish <= end);
        let high = self.high.iter().find(|(exit, f)| {
            f.launch >= first
                && f.launch <= last
                && f.finish <= end
                && regular.is_none_or(|r| f.launch < r.launch && (*exit as u64) < r.launch + 28)
        });
        let flight = high.map(|(_, f)| f).or(regular)?;
        Some((flight.launch, flight.side, flight.crossing))
    }
}

pub fn preceding_side_exit_contact(
    trajectory: &StabilizedBallMotion,
    launch: u64,
    earliest: u64,
    touch_frames: &[u64],
    max_gap: u64,
) -> Option<u64> {
    let points = &trajectory.points;
    let launch = usize::try_from(launch).ok()?;
    let earliest = usize::try_from(earliest).ok()?;
    let entry = (launch.saturating_sub(12).max(earliest)..=launch)
        .rev()
        .find(|&frame| {
            frame >= 5
                && points.get(frame).is_some_and(Option::is_some)
                && points[frame - 5..frame].iter().all(Option::is_none)
        })?;
    let exit = points
        .get(earliest..entry)?
        .iter()
        .rposition(Option::is_some)?
        + earliest;
    let missing = entry - exit - 1;
    if missing as u64 >= max_gap.min(90) {
        return None;
    }
    let a = points[exit]?;
    let b = points[entry]?;
    let distance = |p: [f64; 2]| if a[0] < 0.5 { p[0] } else { 1.0 - p[0] };
    if distance(a) > 0.05 || distance(b) > 0.05 {
        return None;
    }
    let approaching = points[exit.saturating_sub(10).max(earliest)..exit]
        .iter()
        .flatten()
        .any(|&p| distance(p) - distance(a) >= 0.05);
    let returning = points
        .get(entry + 1..=(entry + 10).min(points.len() - 1))?
        .iter()
        .flatten()
        .any(|&p| distance(p) - distance(b) >= 0.05);
    if !approaching || !returning {
        return None;
    }
    let contact_index = touch_frames.partition_point(|&frame| frame <= exit as u64);
    let contact = *touch_frames.get(contact_index.checked_sub(1)?)?;
    if contact < earliest as u64 || !(6..=60).contains(&(exit as u64 - contact)) {
        return None;
    }
    let flight = points.get(contact as usize..=exit)?;
    if flight.first().is_none_or(Option::is_none)
        || flight
            .windows(5)
            .any(|window| window.iter().all(Option::is_none))
        || flight.iter().flatten().count() * 2 < flight.len()
        || distance(flight[0]?) - distance(a) < 0.10
    {
        return None;
    }
    Some(contact)
}
impl ServeFlightDetector {
    pub fn new(court: &CourtTransform) -> Option<Self> {
        let projection = court.flight_projection(NET_HEIGHT_M)?;
        let [a, b, _, _] = court.zones()?.net_surface?;
        let min_arc_length = (a[0] - b[0]).hypot(a[1] - b[1]) * MIN_ARC_NET_SPAN_RATIO;
        Some(Self {
            projection,
            min_arc_length,
            net_top: a[1].max(b[1]),
        })
    }

    pub fn first_ball_hold(
        &self,
        trajectory: &StabilizedBallMotion,
        start: u64,
        end: u64,
    ) -> Option<u64> {
        super::ball_hold::first_hold(&self.projection, trajectory, start, end)
    }

    pub fn first_under_net_crossing(
        &self,
        trajectory: &StabilizedBallMotion,
        start: u64,
        end: u64,
    ) -> Option<u64> {
        super::under_net::first_crossing(&self.projection, trajectory, start, end)
    }

    pub fn supports_opening(
        &self,
        trajectory: &StabilizedBallMotion,
        interval: (u64, u64),
        earliest: u64,
    ) -> bool {
        self.opening_origin(trajectory, interval, earliest)
            .is_some()
    }

    pub fn opening_origin(
        &self,
        trajectory: &StabilizedBallMotion,
        interval: (u64, u64),
        earliest: u64,
    ) -> Option<(u64, CourtSide)> {
        self.opening_flight(trajectory, interval, earliest)
            .map(|(launch, side, _)| (launch, side))
    }

    pub fn opening_flight(
        &self,
        trajectory: &StabilizedBallMotion,
        interval: (u64, u64),
        earliest: u64,
    ) -> Option<(u64, CourtSide, u64)> {
        self.opening_candidates(trajectory, interval)
            .select(interval.0, interval.1, earliest)
    }

    pub fn opening_candidates(
        &self,
        trajectory: &StabilizedBallMotion,
        interval: (u64, u64),
    ) -> OpeningFlights {
        let (start, end) = interval;
        let mut flights = OpeningFlights::default();
        if start > end || end >= trajectory.points.len() as u64 {
            return flights;
        }
        let first = start.saturating_sub(150);
        let last = start.saturating_add(45).min(end.saturating_sub(24));
        for launch in first..=last {
            for span in [24, 30, 36, 45, 54, 63] {
                if launch + span <= end {
                    if let Some((side, crossing)) = self.flight_origin(
                        &trajectory.points[launch as usize..=(launch + span) as usize],
                        None,
                    ) {
                        flights.regular.push(Flight {
                            launch,
                            finish: launch + span,
                            side,
                            crossing: launch + crossing,
                        });
                        break;
                    }
                }
            }
        }
        let (first, last, end) = (first as usize, last as usize, end as usize);
        let points = &trajectory.points;
        let observed = |frame: usize| points[frame];
        for exit in first.saturating_add(8)..=last.saturating_add(28).min(end) {
            let (Some(upper), Some(before)) = (observed(exit), observed(exit - 6)) else {
                continue;
            };
            if upper[1] > 0.035 || before[1] - upper[1] < 0.045 {
                continue;
            }
            for entry in exit + 6..=exit.saturating_add(54).min(end.saturating_sub(3)) {
                let (Some(returned), Some(after)) = (observed(entry), observed(entry + 3)) else {
                    continue;
                };
                if after[1] - returned[1] < 0.025 {
                    continue;
                }
                let hidden = exit + 1..entry;
                let outside_view = |frame: usize| points[frame].is_none_or(|p| p[1] <= 0.01);
                if hidden.clone().filter(|&frame| outside_view(frame)).count() * 2 < hidden.len()
                    || !hidden
                        .clone()
                        .any(|frame| frame + 5 <= entry && (frame..frame + 5).all(&outside_view))
                {
                    continue;
                }
                for launch in
                    (exit.saturating_sub(30).max(first)..=exit.saturating_sub(8).min(last)).rev()
                {
                    for tail in [3, 5, 7, 10, 12] {
                        let finish = entry + tail;
                        if finish > end || finish - launch > 84 {
                            continue;
                        }
                        if let Some((side, crossing)) = self.flight_origin(
                            &points[launch..=finish],
                            Some((exit + 1 - launch, entry - launch)),
                        ) {
                            flights.high.push((
                                exit,
                                Flight {
                                    launch: launch as u64,
                                    finish: finish as u64,
                                    side,
                                    crossing: launch as u64 + crossing,
                                },
                            ));
                            break;
                        }
                    }
                }
            }
        }
        flights
    }

    fn possible_service_origin(&self, image: [f64; 2], later: Option<[f64; 2]>) -> bool {
        let edge = (image[0] - 0.5).abs();
        let entering = edge >= 0.4 && later.is_some_and(|p| edge - (p[0] - 0.5).abs() >= 0.05);
        let max_height = if entering { 5.5 } else { 3.5 };
        [1.5, max_height].into_iter().any(|height| {
            crate::ball_flight::position_at_height(self.projection, image, height)
                .is_some_and(|[x, _, _]| x.abs() >= MIN_SERVICE_DEPTH)
        })
    }

    fn flight_origin(
        &self,
        points: &[Option<[f64; 2]>],
        gap: Option<(usize, usize)>,
    ) -> Option<(CourtSide, u64)> {
        let real = |range: std::ops::Range<usize>| range.filter(|&i| points[i].is_some()).count();
        let continuous = |slice: &[Option<[f64; 2]>]| {
            !slice
                .windows(5)
                .any(|window| window.iter().all(Option::is_none))
        };
        if points.first().is_none_or(Option::is_none) || points.last().is_none_or(Option::is_none) {
            return None;
        }
        if let Some((left, right)) = gap {
            if real(0..left) < 8
                || real(right..points.len()) < 4
                || !continuous(&points[..left])
                || !continuous(&points[right..])
            {
                return None;
            }
        } else if !continuous(points) || real(0..points.len()) * 10 < (points.len() - 1) * 7 {
            return None;
        }
        let hidden = |frame| gap.is_some_and(|(left, right)| (left..right).contains(&frame));
        let [x, y, z, vx, vy, vz] = fit_projected_ballistic_flight(
            &self.projection,
            points.iter().enumerate().filter_map(|(frame, point)| {
                if hidden(frame) {
                    return None;
                }
                Some((frame as f64 / 30.0, (*point)?))
            }),
        )?;
        let duration = (points.len() - 1) as f64 / 30.0;
        if !(MIN_SERVICE_DEPTH..=17.0).contains(&x.abs())
            || !(0.3..=4.0).contains(&z)
            || y.abs() > 8.0
            || vx.abs() < 1.0
        {
            return None;
        }
        let crossing = -x / vx;
        let height = |t: f64| z + vz * t - GRAVITY_HALF * t * t;
        let final_x = x + vx * duration;
        if crossing <= 0.25
            || crossing >= duration
            || height(crossing) < NET_HEIGHT_M - 0.43
            || (y + vy * crossing).abs() > 5.5
            || final_x * x >= 0.0
            || final_x.abs() < 1.0
            || height(duration) < 0.0
        {
            return None;
        }
        let mut error = 0.0;
        let mut count = 0;
        let mut hidden_high = 0;
        let mut hidden_top = false;
        let mut arc_length = 0.0;
        let mut previous: Option<[f64; 2]> = None;
        for (frame, point) in points.iter().enumerate() {
            let t = frame as f64 / 30.0;
            let position = [x + vx * t, y + vy * t, height(t), 1.0];
            let projected = self
                .projection
                .map(|row| row.iter().zip(position).map(|(a, b)| a * b).sum::<f64>());
            if projected[2] <= 0.0 {
                return None;
            }
            let image_point = [projected[0] / projected[2], projected[1] / projected[2]];
            if let Some(last) = previous {
                arc_length += (image_point[0] - last[0]).hypot(image_point[1] - last[1]);
            }
            previous = Some(image_point);
            if hidden(frame) {
                let py = image_point[1];
                hidden_high += usize::from(py < 0.08);
                hidden_top |= py < 0.025;
                continue;
            }
            let Some(point) = point else { continue };
            let residual = (projected[0] / projected[2] - point[0])
                .hypot(projected[1] / projected[2] - point[1]);
            if !residual.is_finite() || residual > 0.07 {
                return None;
            }
            error += residual * residual;
            count += 1;
        }
        (count > 0
            && arc_length >= self.min_arc_length
            && (error / f64::from(count)).sqrt() <= 0.018
            && gap.is_none_or(|(left, right)| hidden_top && hidden_high * 3 >= right - left))
        .then_some((
            if x < 0.0 {
                CourtSide::Near
            } else {
                CourtSide::Far
            },
            (crossing * 30.0).ceil() as u64,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_requires_more_than_five_seconds_after_a_moving_contact() {
        let mut motion = trajectory([9., 0., 2.], [-12., 0., 5.]);
        motion.points = vec![None; 240];
        for i in 0..=30 {
            motion.points[i] = Some([0.3 + i as f64 * 0.008, 0.5]);
        }
        for start in [165, 166] {
            motion.points[165..].fill(None);
            for i in 0..30 {
                motion.points[start + i] = Some([0.9 - i as f64 * 0.02, 0.32 - i as f64 * 0.006]);
            }
            let expected = if start == 165 { vec![] } else { vec![166] };
            assert_eq!(serve_candidates(&motion, &[15], &[], None, &[]), expected);
            assert_eq!(
                serve_candidates(&motion, &[15], &[start as u64], None, &[]),
                expected
            );
        }
    }

    #[test]
    fn long_flights_are_counted_once_before_rally_filtering() {
        let mut motion = trajectory([9., 0., 2.], [-12., 0., 5.]);
        motion.points = vec![None; 500];
        for start in [10, 70, 230, 430] {
            for i in 0..25 {
                motion.points[start + i] = Some([0.9 - i as f64 * 0.02, 0.28 - i as f64 * 0.006]);
            }
        }
        motion.points[430..455].fill(Some([0.4, 0.3]));
        assert_eq!(serve_candidates(&motion, &[], &[], None, &[]), [10, 230]);
        assert_eq!(
            serve_candidates(&motion, &[], &[12, 14], None, &[]),
            [12, 230]
        );
        motion.points.iter_mut().flatten().for_each(|p| p[1] += 0.6);
        assert!(serve_candidates(&motion, &[], &[], Some(&detector()), &[]).is_empty());
    }

    fn project([x, y, z]: [f64; 3]) -> [f64; 2] {
        let depth = 1.0 + 0.05 * x;
        [
            (0.5 + 0.03 * x + 0.04 * y) / depth,
            (0.5 - 0.01 * x - 0.09 * z) / depth,
        ]
    }

    fn detector() -> ServeFlightDetector {
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let net = [[0.0, -4.5, NET_HEIGHT_M], [0.0, 4.5, NET_HEIGHT_M]].map(project);
        ServeFlightDetector::new(
            &CourtTransform::new(corners)
                .unwrap()
                .with_net(Some(net))
                .unwrap(),
        )
        .unwrap()
    }

    fn trajectory(position: [f64; 3], velocity: [f64; 3]) -> StabilizedBallMotion {
        let points: Vec<_> = (0..=39)
            .map(|frame| {
                let t = f64::from(frame) / 30.0;
                let [x, y, z] = std::array::from_fn(|i| position[i] + velocity[i] * t);
                Some(project([x, y, z - GRAVITY_HALF * t * t]))
            })
            .collect();
        StabilizedBallMotion {
            observed_frames: points.len(),
            confidence_frames: points.len(),
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        }
    }

    #[test]
    fn side_exit_recovers_short_opening_contact_only_with_matching_return() {
        let mut points = vec![None; 180];
        for (frame, point) in points.iter_mut().enumerate().take(35).skip(5) {
            *point = Some([
                0.60 - (frame - 5) as f64 * 0.02,
                0.50 - (frame - 5) as f64 * 0.008,
            ]);
        }
        for (frame, point) in points.iter_mut().enumerate().take(130).skip(71) {
            *point = Some([0.004 + (frame - 71) as f64 * 0.01, 0.30]);
        }
        let mut motion = trajectory([-9.0, 0.0, 2.2], [12.0, 1.0, 5.5]);
        motion.points = points;
        assert_eq!(
            preceding_side_exit_contact(&motion, 71, 0, &[12], 90),
            Some(12)
        );
        assert_eq!(
            preceding_side_exit_contact(&motion, 71, 13, &[12], 90),
            None
        );
        assert_eq!(preceding_side_exit_contact(&motion, 71, 0, &[], 90), None);
        assert_eq!(preceding_side_exit_contact(&motion, 71, 0, &[12], 36), None);
        for point in motion.points[71..130].iter_mut().flatten() {
            point[0] = 1.0 - point[0];
        }
        assert_eq!(preceding_side_exit_contact(&motion, 71, 0, &[12], 90), None);
    }
    #[test]
    fn opening_flight_crosses_net_from_both_service_zones() {
        let detector = detector();
        for direction in [-1.0, 1.0] {
            let flight = trajectory([direction * 9.0, 0.0, 2.2], [-direction * 12.0, 1.0, 5.5]);
            assert!(detector.supports_opening(&flight, (0, 39), 0));
            let (launch, side) = detector.opening_origin(&flight, (0, 39), 0).unwrap();
            assert_eq!(launch, 0);
            let (_, _, crossing) = detector.opening_flight(&flight, (0, 39), 0).unwrap();
            assert!((22..=23).contains(&crossing));
            assert_eq!(
                side,
                if direction < 0.0 {
                    crate::court_geometry::CourtSide::Near
                } else {
                    crate::court_geometry::CourtSide::Far
                }
            );
        }
    }

    #[test]
    fn opening_keeps_first_valid_frame_between_three_frame_steps() {
        let mut flight = trajectory([-9.0, 0.0, 2.2], [12.0, 1.0, 5.5]);
        flight.points.insert(0, None);
        flight.interpolated.insert(0, false);
        assert_eq!(detector().opening_origin(&flight, (1, 40), 0).unwrap().0, 1);
    }

    #[test]
    fn short_spatial_arc_is_not_a_confirmed_opening() {
        let detector = detector();
        let mut motion = trajectory([1.5, 0.0, 2.6], [-3.2, 0.4, 4.9]);
        motion.points[25..].fill(None);
        assert!(!detector.supports_opening(&motion, (0, 39), 0));

        let mut sustained = trajectory([-9.0, 0.0, 2.2], [15.0, 1.0, 5.5]);
        sustained.points[25..].fill(None);
        assert!(detector.supports_opening(&sustained, (0, 39), 0));
    }

    #[test]
    fn intermediate_arc_does_not_confirm_a_serve() {
        let detector = detector();
        let mut motion = trajectory([3.0, 0.0, 2.2], [-8.0, 0.0, 5.5]);
        motion.points[25..].fill(None);
        assert!(!detector.supports_opening(&motion, (0, 39), 0));
    }

    #[test]
    fn opening_after_stationary_remote_ball_keeps_observed_launch() {
        use crate::ball_interpolation::{
            stabilize_ball_motion, BallStabilizerSettings, ScoredBallSample,
        };

        let flight = trajectory([-9.0, 0.0, 2.2], [12.0, 1.0, 5.5]);
        let mut samples = (0..45)
            .map(|frame| ScoredBallSample {
                frame,
                point: [0.95, 0.80],
                confidence: 0.9,
            })
            .collect::<Vec<_>>();
        samples.extend(
            flight
                .points
                .iter()
                .enumerate()
                .map(|(index, point)| ScoredBallSample {
                    frame: 45 + index,
                    point: point.unwrap(),
                    confidence: 0.8,
                }),
        );
        let motion =
            stabilize_ball_motion(&samples, 85, BallStabilizerSettings::default()).unwrap();
        assert_eq!(motion.points[45], flight.points[0]);
        assert!(!motion.interpolated[45]);
        assert!(!motion.rejected_frames.contains(&45));
        assert!(detector().supports_opening(&motion, (45, 84), 0));
    }
    #[test]
    fn local_toss_low_flight_and_midcourt_crossing_are_rejected() {
        let detector = detector();
        let toss = trajectory([8.5, 0.0, 1.8], [-0.5, 0.5, 5.5]);
        assert!(!detector.supports_opening(&toss, (0, 39), 0));
        let low = trajectory([9.0, 0.0, 1.0], [-12.0, 0.0, 3.2]);
        assert!(!detector.supports_opening(&low, (0, 39), 0));
        let in_court = trajectory([3.0, 0.0, 2.2], [-8.0, 0.0, 5.5]);
        assert!(!detector.supports_opening(&in_court, (0, 39), 0));
        assert!(serve_candidates(&in_court, &[], &[], Some(&detector), &[]).is_empty());
    }

    #[test]
    fn ball_hold_uses_stabilized_airborne_stop_and_rejects_apex_and_loss() {
        let detector = detector();
        let mut motion = trajectory([-3.0, 0.0, 2.9], [1.5, 0.3, 0.0]);
        let caught = motion.points[18];
        motion.points[18..=34].fill(caught);
        let hold = detector.first_ball_hold(&motion, 0, 34).unwrap();
        assert!((17..=19).contains(&hold), "{hold}");
        let mut carried = motion.clone();
        let center = caught.unwrap();
        for (i, point) in carried.points[18..=34].iter_mut().enumerate() {
            *point = Some([center[0] + i as f64 * 0.0012, center[1] + i as f64 * 0.0007]);
        }
        let hold = detector.first_ball_hold(&carried, 0, 34).unwrap();
        assert!((17..=19).contains(&hold), "{hold}");
        let mut hidden = motion.clone();
        hidden.interpolated[19..=34].fill(true);
        assert_eq!(
            detector.first_ball_hold(&hidden, 0, 34),
            detector.first_ball_hold(&motion, 0, 34)
        );
        let mut short = motion.clone();
        short.points[25..=34].fill(None);
        assert_eq!(detector.first_ball_hold(&short, 0, 34), None);
        let apex = trajectory([-3.0, 0.0, 1.5], [0.0, 0.0, 5.5]);
        assert_eq!(detector.first_ball_hold(&apex, 0, 39), None);
        let rest = trajectory([-3.0, 0.0, 0.1], [1.5, 0.0, 0.0]);
        assert_eq!(detector.first_ball_hold(&rest, 0, 39), None);
    }

    #[test]
    fn under_net_crossing_uses_stabilized_ballistic_flight_in_both_directions() {
        let detector = detector();
        for direction in [-1.0, 1.0] {
            let low = trajectory([direction * 3.0, 0.0, 0.8], [-direction * 6.0, 0.0, 2.4]);
            let crossing = detector.first_under_net_crossing(&low, 0, 29).unwrap();
            assert!((14..=16).contains(&crossing));
            let high = trajectory([direction * 3.0, 0.0, 2.4], [-direction * 6.0, 0.0, 3.0]);
            assert_eq!(detector.first_under_net_crossing(&high, 0, 29), None);
            let local = trajectory([direction * 3.0, 0.0, 0.8], [direction * 2.0, 0.0, 2.4]);
            assert_eq!(detector.first_under_net_crossing(&local, 0, 29), None);
            let outside = trajectory([direction * 3.0, 6.0, 0.8], [-direction * 6.0, 0.0, 2.4]);
            assert_eq!(detector.first_under_net_crossing(&outside, 0, 29), None);
            let mut hidden = low;
            hidden.interpolated[10..=20].fill(true);
            assert_eq!(
                detector.first_under_net_crossing(&hidden, 0, 29),
                Some(crossing)
            );
        }
    }
    #[test]
    fn high_serve_can_leave_frame_without_accepting_unrelated_ball() {
        let detector = detector();
        let points: Vec<_> = (0..=60)
            .map(|frame| {
                let t = f64::from(frame) / 30.0;
                let point = project([9.0 - 10.0 * t, 0.0, 2.2 + 9.0 * t - GRAVITY_HALF * t * t]);
                (point[1] >= 0.0).then_some(point)
            })
            .collect();
        let mut flight = StabilizedBallMotion {
            observed_frames: points.len(),
            confidence_frames: points.len(),
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        };
        assert!(detector.supports_opening(&flight, (0, 60), 0));
        let gap = flight.points.iter().position(Option::is_none).unwrap();
        flight.points[gap + 5..gap + 8].fill(Some([0.8, 0.5]));
        assert!(detector.supports_opening(&flight, (0, 60), 0));
        flight.points[40..].fill(None);
        assert!(!detector.supports_opening(&flight, (0, 60), 0));
    }

    #[test]
    fn high_serve_with_interpolated_offscreen_gap_keeps_opening() {
        let detector = detector();
        let mut points: Vec<_> = (0..=60)
            .map(|frame| {
                let t = f64::from(frame) / 30.0;
                let point = project([9.0 - 10.0 * t, 0.0, 2.2 + 9.0 * t - GRAVITY_HALF * t * t]);
                (point[1] >= 0.0).then_some(point)
            })
            .collect();
        let mut interpolated = vec![false; points.len()];
        for (frame, point) in points.iter_mut().enumerate() {
            if point.is_none() {
                let t = frame as f64 / 30.0;
                *point = Some([project([9.0 - 10.0 * t, 0.0, 2.2])[0], 0.005]);
                interpolated[frame] = true;
            }
        }
        let motion = StabilizedBallMotion {
            observed_frames: interpolated.iter().filter(|&&value| !value).count(),
            confidence_frames: points.len(),
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
            interpolated,
        };
        assert!(detector.supports_opening(&motion, (0, 60), 0));
    }

    #[test]
    fn opening_recovers_earlier_high_serve_instead_of_later_opposite_flight() {
        let early = (0..=60).map(|frame| {
            let t = f64::from(frame) / 30.0;
            let point = project([9.0 - 10.0 * t, 0.0, 2.2 + 9.0 * t - GRAVITY_HALF * t * t]);
            (point[1] >= 0.0).then_some(point)
        });
        let mut points = vec![None; 180];
        for (frame, point) in early.enumerate() {
            points[frame + 10] = point;
        }
        let later = trajectory([-9.0, 0.0, 2.2], [12.0, 1.0, 5.5]);
        points[130..170].copy_from_slice(&later.points);
        let motion = StabilizedBallMotion {
            observed_frames: points.iter().flatten().count(),
            confidence_frames: points.iter().flatten().count(),
            interpolated: vec![false; points.len()],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            points,
        };
        let detector = detector();
        let (launch, side, crossing) = detector.opening_flight(&motion, (130, 179), 0).unwrap();
        assert!((10..=20).contains(&launch), "launch={launch}");
        assert_eq!(side, CourtSide::Far);
        assert!(crossing < 100);
        let (launch, side, _) = detector.opening_flight(&motion, (130, 179), 100).unwrap();
        assert_eq!(launch, 130);
        assert_eq!(side, CourtSide::Near);
    }

    #[test]
    fn opening_is_invariant_to_interpolation_provenance() {
        let detector = detector();
        let mut flight = trajectory([9.0, 0.0, 2.2], [-12.0, 1.0, 5.5]);
        flight.interpolated[17..22].fill(true);
        assert!(detector.supports_opening(&flight, (0, 39), 0));
        flight.interpolated.fill(true);
        assert!(detector.supports_opening(&flight, (0, 39), 0));
        flight.interpolated.fill(false);
        flight.points[17..22].fill(None);
        assert!(!detector.supports_opening(&flight, (0, 39), 0));
    }
}
