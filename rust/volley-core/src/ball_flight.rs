use crate::{court_geometry::CourtTransform, motion::BallObservation};
use std::collections::BTreeMap;

pub(crate) const GRAVITY_HALF: f64 = 4.905;

#[derive(Clone, Copy)]
struct SpatialArc {
    fits: [[f64; 6]; 2],
    residual: f64,
}

fn flight_position(fit: [f64; 6], t: f64) -> [f64; 3] {
    [
        fit[0] + fit[3] * t,
        fit[1] + fit[4] * t,
        fit[2] + fit[5] * t - GRAVITY_HALF * t * t,
    ]
}

fn spatial_distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}

pub fn spatial_link_supported(a: [f64; 3], b: [f64; 3]) -> bool {
    spatial_distance(a, b) <= 35.0 / 30.0 + 0.15
}

struct SpatialEstimator<'a> {
    court: &'a CourtTransform,
    points: &'a [BallObservation],
    projection: [[f64; 4]; 3],
    arcs: BTreeMap<(i64, bool), Option<SpatialArc>>,
}

impl<'a> SpatialEstimator<'a> {
    fn new(court: &'a CourtTransform, points: &'a [BallObservation]) -> Option<Self> {
        Some(Self {
            court,
            points,
            projection: court.spatial_projection()?,
            arcs: BTreeMap::new(),
        })
    }

    fn arc(&mut self, anchor: i64, before: bool) -> Option<SpatialArc> {
        let court = self.court;
        let points = self.points;
        let projection = self.projection;
        *self.arcs.entry((anchor, before)).or_insert_with(|| {
            let fits = crate::motion::ground_detector::consistent_contact_fits(
                points,
                anchor,
                before,
                &projection,
                [1.0, 1.0],
            )?;
            let (start, end) = if before {
                (anchor - 30, anchor)
            } else {
                (anchor, anchor + 30)
            };
            let lo = points.partition_point(|p| p.frame < start);
            let hi = points.partition_point(|p| p.frame <= end);
            let samples = points.get(lo..hi)?;
            let mut error = 0.0;
            for sample in samples {
                let p = flight_position(fits[1], (sample.frame - anchor) as f64 / 30.0);
                if p[2] < -0.5 || p[2] > 10.0 {
                    return None;
                }
                let image = court.project_world(p)?;
                error += (image[0] - sample.x).powi(2) + (image[1] - sample.y).powi(2);
            }
            Some(SpatialArc {
                fits,
                residual: (error / samples.len() as f64).sqrt(),
            })
        })
    }

    fn position(&mut self, frame: i64) -> Option<[f64; 3]> {
        let measured = self.points[self.points.binary_search_by_key(&frame, |p| p.frame).ok()?];
        let first = (frame - 24).div_euclid(6) * 6;
        let mut anchors: Vec<_> = (0..=8)
            .map(|i| first + i * 6)
            .filter(|a| (a - frame).abs() <= 24)
            .collect();
        if !anchors.contains(&frame) {
            anchors.push(frame);
        }
        let mut candidates = Vec::new();
        for anchor in anchors {
            for before in [true, false] {
                if (before && anchor < frame) || (!before && anchor > frame) {
                    continue;
                }
                let Some(arc) = self.arc(anchor, before) else {
                    continue;
                };
                let t = (frame - anchor) as f64 / 30.0;
                let a = flight_position(arc.fits[0], t);
                let b = flight_position(arc.fits[1], t);
                let disagreement = spatial_distance(a, b);
                if disagreement > 1.0
                    || b[0].abs() > 20.0
                    || b[1].abs() > 10.0
                    || !(0.0..=10.0).contains(&b[2])
                {
                    continue;
                }
                let Some(image) = self.court.project_world(b) else {
                    continue;
                };
                let residual = (image[0] - measured.x).hypot(image[1] - measured.y);
                if residual > 0.015 {
                    continue;
                }
                let score = arc.residual
                    + 0.0015 * disagreement
                    + 0.2 * residual
                    + 0.0001 * (t.abs() - 0.4).abs();
                candidates.push((score, b));
            }
        }
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        let &(score, best) = candidates.first()?;
        if candidates
            .iter()
            .skip(1)
            .any(|(s, p)| *s - score <= 0.0005 && spatial_distance(best, *p) > 2.0)
        {
            return None;
        }
        Some(best)
    }
}

pub fn estimate_spatial_trajectory(
    court: &CourtTransform,
    points: &[BallObservation],
    frames: impl IntoIterator<Item = i64>,
) -> Vec<Option<[f64; 3]>> {
    let mut estimator = SpatialEstimator::new(court, points);
    frames
        .into_iter()
        .map(|frame| estimator.as_mut().and_then(|e| e.position(frame)))
        .collect()
}

pub fn estimate_spatial_position(
    court: &CourtTransform,
    points: &[BallObservation],
    frame: i64,
) -> Option<[f64; 3]> {
    SpatialEstimator::new(court, points)?.position(frame)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialBallSample {
    pub position: [f64; 3],
    pub interpolated: bool,
}

const SPATIAL_MAX_MISSING_FRAMES: i64 = 6;

#[derive(Clone, Copy)]
struct StabilizedArc {
    start: i64,
    end: i64,
    fit: [f64; 6],
    residual: f64,
}

impl StabilizedArc {
    fn at(self, frame: i64) -> [f64; 3] {
        flight_position(self.fit, (frame - self.start) as f64 / 30.0)
    }
}

fn fit_spatial_arc(
    court: &CourtTransform,
    projection: &[[f64; 4]; 3],
    samples: &[BallObservation],
) -> Option<StabilizedArc> {
    let start = samples.first()?.frame;
    let end = samples.last()?.frame;
    let span = end - start;
    if !(18..=30).contains(&span)
        || samples.len() * 10 < (span as usize + 1) * 7
        || samples
            .windows(2)
            .any(|p| !(1..=SPATIAL_MAX_MISSING_FRAMES + 1).contains(&(p[1].frame - p[0].frame)))
    {
        return None;
    }
    let input = |p: &BallObservation| ((p.frame - start) as f64 / 30.0, [p.x, p.y]);
    let fit = fit_projected_ballistic_flight(projection, samples.iter().map(input))?;
    let even = fit_projected_ballistic_flight(projection, samples.iter().step_by(2).map(input))?;
    let odd =
        fit_projected_ballistic_flight(projection, samples.iter().skip(1).step_by(2).map(input))?;
    for frame in [start, start + span / 2, end] {
        let t = (frame - start) as f64 / 30.0;
        if spatial_distance(flight_position(even, t), flight_position(odd, t)) > 0.8 {
            return None;
        }
    }
    let arc = StabilizedArc {
        start,
        end,
        fit,
        residual: 0.0,
    };
    for frame in start..=end {
        let [x, y, z] = arc.at(frame);
        let vz = fit[5] - 2.0 * GRAVITY_HALF * (frame - start) as f64 / 30.0;
        if x.abs() > 20.0
            || y.abs() > 10.0
            || !(0.0..=10.0).contains(&z)
            || fit[3].hypot(fit[4]).hypot(vz) > 35.0
        {
            return None;
        }
    }
    let mut error = 0.0;
    for sample in samples {
        let image = court.project_world(arc.at(sample.frame))?;
        let residual = (image[0] - sample.x).hypot(image[1] - sample.y);
        if residual > 0.012 {
            return None;
        }
        error += residual * residual;
    }
    let rms = (error / samples.len() as f64).sqrt();
    (rms <= 0.005).then_some(StabilizedArc {
        residual: rms,
        ..arc
    })
}

pub fn stabilize_spatial_trajectory(
    court: &CourtTransform,
    observations: &[BallObservation],
    frames: impl IntoIterator<Item = i64>,
) -> Vec<Option<SpatialBallSample>> {
    let frames: Vec<_> = frames.into_iter().collect();
    let empty = || vec![None; frames.len()];
    let Some(projection) = court.spatial_projection() else {
        return empty();
    };
    if observations
        .iter()
        .any(|p| p.frame < 0 || !p.x.is_finite() || !p.y.is_finite())
        || observations.windows(2).any(|p| p[0].frame >= p[1].frame)
    {
        return empty();
    }
    let mut arcs = Vec::new();
    for (i, sample) in observations.iter().enumerate() {
        if i > 0
            && sample.frame % 3 != 0
            && sample.frame - observations[i - 1].frame <= SPATIAL_MAX_MISSING_FRAMES + 1
        {
            continue;
        }
        for span in [30, 24, 18] {
            let end = observations.partition_point(|p| p.frame <= sample.frame + span);
            if let Some(arc) = fit_spatial_arc(court, &projection, &observations[i..end]) {
                arcs.push(arc);
            }
        }
    }
    arcs.sort_by(|a, b| {
        (b.end - b.start)
            .cmp(&(a.end - a.start))
            .then_with(|| a.residual.total_cmp(&b.residual))
            .then_with(|| a.start.cmp(&b.start))
    });
    let mut accepted: BTreeMap<i64, [f64; 3]> = BTreeMap::new();
    for arc in arcs {
        if accepted
            .range(arc.start..=arc.end)
            .any(|(frame, p)| spatial_distance(*p, arc.at(*frame)) > 0.8)
        {
            continue;
        }
        for frame in arc.start..=arc.end {
            accepted.entry(frame).or_insert_with(|| arc.at(frame));
        }
    }
    let mut estimator = SpatialEstimator::new(court, observations);
    frames
        .into_iter()
        .map(|frame| {
            let measured = observations
                .binary_search_by_key(&frame, |p| p.frame)
                .is_ok();
            let position = accepted.get(&frame).copied().or_else(|| {
                if measured {
                    estimator.as_mut()?.position(frame)
                } else {
                    None
                }
            })?;
            Some(SpatialBallSample {
                position,
                interpolated: !measured,
            })
        })
        .collect()
}

pub(crate) fn fit_projected_ballistic_flight(
    projection: &[[f64; 4]; 3],
    observations: impl IntoIterator<Item = (f64, [f64; 2])>,
) -> Option<[f64; 6]> {
    let mut normal = [[0.0; 7]; 6];
    for (t, point) in observations {
        if !t.is_finite() || !point.iter().all(|coordinate| coordinate.is_finite()) {
            return None;
        }
        for (axis, coordinate) in point.iter().copied().enumerate() {
            let q = std::array::from_fn::<_, 4, _>(|j| {
                projection[axis][j] - coordinate * projection[2][j]
            });
            let row = [q[0], q[1], q[2], q[0] * t, q[1] * t, q[2] * t];
            let rhs = -q[3] + q[2] * GRAVITY_HALF * t * t;
            for (i, &a) in row.iter().enumerate() {
                for (j, &b) in row.iter().enumerate() {
                    normal[i][j] += a * b;
                }
                normal[i][6] += a * rhs;
            }
        }
    }
    solve(normal)
}

fn solve(mut rows: [[f64; 7]; 6]) -> Option<[f64; 6]> {
    for pivot in 0..6 {
        let best =
            (pivot..6).max_by(|&a, &b| rows[a][pivot].abs().total_cmp(&rows[b][pivot].abs()))?;
        if rows[best][pivot].abs() < 1e-10 {
            return None;
        }
        rows.swap(pivot, best);
        let divisor = rows[pivot][pivot];
        for value in &mut rows[pivot][pivot..] {
            *value /= divisor;
        }
        let normalized = rows[pivot];
        for (i, row) in rows.iter_mut().enumerate() {
            if i == pivot {
                continue;
            }
            let factor = row[pivot];
            for j in pivot..7 {
                row[j] -= factor * normalized[j];
            }
        }
    }
    let result = rows.map(|row| row[6]);
    result.iter().all(|v| v.is_finite()).then_some(result)
}

#[cfg(test)]
mod spatial_tests {
    use super::*;
    use crate::{court_geometry::CourtTransform, motion::BallObservation};

    #[test]
    fn spatial_stabilizer_reconstructs_bounded_occlusion_without_changing_observations() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let expected = |frame: i64| {
            let t = (frame - 30) as f64 / 30.0;
            [1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t]
        };
        let points: Vec<_> = (0..=60)
            .filter(|frame| !(28..=32).contains(frame))
            .map(|frame| {
                let [x, y] = project(expected(frame));
                BallObservation { frame, x, y }
            })
            .collect();
        let recovered = stabilize_spatial_trajectory(&court, &points, 0..=60);
        for (frame, sample) in recovered.iter().enumerate().take(33).skip(28) {
            let value = sample.expect("bounded gap must be reconstructed");
            assert!(value.interpolated);
            assert!(spatial_distance(value.position, expected(frame as i64)) < 1e-5);
        }
        assert!(!recovered[27].unwrap().interpolated);
        assert!(recovered[27..=33]
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
        let long: Vec<_> = points
            .iter()
            .copied()
            .filter(|p| !(24..=37).contains(&p.frame))
            .collect();
        let uncertain = stabilize_spatial_trajectory(&court, &long, 0..=60);
        assert!(uncertain[24..=37].iter().all(Option::is_none));
        assert!(stabilize_spatial_trajectory(&court, &points, 61..=65)
            .iter()
            .all(Option::is_none));
        assert!(estimate_spatial_position(&court, &points, 30).is_none());
    }

    #[test]
    fn spatial_position_uses_court_camera_and_rejects_missing_frame() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let points: Vec<_> = (0..=60)
            .map(|frame| {
                let t = (frame - 30) as f64 / 30.0;
                let [x, y] = project([1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t]);
                BallObservation { frame, x, y }
            })
            .collect();
        let short = &points[15..46];
        for frame in 21..=39 {
            let t = (frame - 30) as f64 / 30.0;
            let expected = [1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t];
            let recovered = estimate_spatial_position(&court, short, frame)
                .unwrap_or_else(|| panic!("Valid flight arc missing at {frame}"));
            assert!(recovered
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 1e-6));
        }
        let estimates = estimate_spatial_trajectory(&court, short, 15..=45);
        assert!(estimates.iter().filter(|p| p.is_some()).count() >= 25);
        assert!(estimates.windows(2).all(|pair| match pair {
            [Some(a), Some(b)] => spatial_link_supported(*a, *b),
            _ => true,
        }));
        let missing: Vec<_> = points.iter().copied().filter(|p| p.frame != 30).collect();
        assert_eq!(estimate_spatial_position(&court, &missing, 30), None);
        assert!(!spatial_link_supported([0.0, 0.0, 1.0], [5.0, 0.0, 1.0]));
        assert!(spatial_link_supported([0.0, 0.0, 1.0], [0.2, 0.1, 1.1]));
        let p = estimate_spatial_position(&court, &points, 30).unwrap();
        assert!(
            (p[0] - 1.0).abs() < 1e-6 && (p[1] - 0.3).abs() < 1e-6 && (p[2] - 6.0).abs() < 1e-6
        );
        assert!(estimate_spatial_position(&court, &points, 61).is_none());
        assert!(
            estimate_spatial_position(&CourtTransform::new(corners).unwrap(), &points, 30)
                .is_none()
        );
    }
}
