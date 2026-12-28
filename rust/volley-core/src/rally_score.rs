use crate::court_geometry::{CourtSide, CourtTransform};

pub const RALLY_SCORE_VERSION: &str = "projected_landing_v16";

pub fn scoring_landing<'a>(
    landing: &'a str,
    position: Option<[f64; 2]>,
    court: Option<&CourtTransform>,
) -> &'a str {
    scoring_landing_with_observed_center(landing, position, court, None)
}

pub fn scoring_landing_with_observed_center<'a>(
    landing: &'a str,
    position: Option<[f64; 2]>,
    court: Option<&CourtTransform>,
    observed_center: Option<[f64; 2]>,
) -> &'a str {
    if landing != "line_uncertain" {
        return landing;
    }
    let Some((court, point)) = court.zip(position) else {
        return landing;
    };
    let Some([x, y]) = court.to_court(point) else {
        return landing;
    };
    let side = |x: f64| {
        if x < -0.15 {
            "near_half"
        } else if x > 0.15 {
            "far_half"
        } else {
            "line_uncertain"
        }
    };
    if x.abs() > 0.15 {
        return side(x);
    }
    if y.abs() <= crate::court_geometry::COURT_WIDTH_M / 2.0 {
        if let Some(center) =
            observed_center.filter(|[u, v]| (u - point[0]).hypot(v - point[1]) <= 0.006)
        {
            if let Some((corrected, measured)) =
                ball_center_footprint(court, point).zip(ball_center_footprint(court, center))
            {
                let in_court = |[cx, cy]: [f64; 2]| {
                    cy.abs() <= crate::court_geometry::COURT_WIDTH_M / 2.0
                        && cx.abs() <= crate::court_geometry::COURT_LENGTH_M / 2.0
                };
                if in_court(corrected)
                    && in_court(measured)
                    && side(corrected[0]) == side(measured[0])
                {
                    return side(corrected[0]);
                }
            }
        }
    }
    landing
}

pub fn scoring_landing_with_observed_box<'a>(
    landing: &'a str,
    position: Option<[f64; 2]>,
    court: Option<&CourtTransform>,
    observed: Option<[f64; 4]>,
) -> &'a str {
    let bbox = observed.filter(|&[x1, y1, x2, y2]| {
        [x1, y1, x2, y2].iter().all(|v| (0.0..=1.0).contains(v)) && x1 < x2 && y1 < y2
    });
    let center = bbox.map(|[x1, y1, x2, y2]| [(x1 + x2) / 2.0, (y1 + y2) / 2.0]);
    let result = scoring_landing_with_observed_center(landing, position, court, center);
    if result != "line_uncertain" {
        return result;
    }
    let evidence = || {
        let court = court?;
        let point = position?;
        let center = center?;
        let [_, _, _, bottom_y] = bbox?;
        if (center[0] - point[0]).hypot(center[1] - point[1]) > 0.006 {
            return None;
        }
        let [x, y] = court.to_court(point)?;
        if x.abs() > 0.15 || y.abs() > crate::court_geometry::COURT_WIDTH_M / 2.0 {
            return None;
        }
        let corrected = ball_center_footprint(court, point)?;
        let measured = ball_center_footprint(court, center)?;
        let lower_edge = court.to_court([center[0], bottom_y])?;
        let in_court = |[cx, cy]: [f64; 2]| {
            cx.abs() <= crate::court_geometry::COURT_LENGTH_M / 2.0
                && cy.abs() <= crate::court_geometry::COURT_WIDTH_M / 2.0
        };
        let side = corrected[0].signum();
        if corrected[0].abs() < 0.075
            || measured[0].abs() < 0.075
            || lower_edge[0].abs() < 0.25
            || measured[0].signum() != side
            || lower_edge[0].signum() != side
            || ![corrected, measured, lower_edge].into_iter().all(in_court)
        {
            return None;
        }
        Some(if side < 0.0 { "near_half" } else { "far_half" })
    };
    evidence().unwrap_or(result)
}

fn ball_center_footprint(court: &CourtTransform, [u, v]: [f64; 2]) -> Option<[f64; 2]> {
    image_at_height(court, [u, v], 0.105)
}
fn image_at_height(court: &CourtTransform, [u, v]: [f64; 2], height: f64) -> Option<[f64; 2]> {
    let p = court.flight_projection(2.43)?;
    let a = p[0][0] - u * p[2][0];
    let b = p[0][1] - u * p[2][1];
    let c = p[1][0] - v * p[2][0];
    let d = p[1][1] - v * p[2][1];
    let e = u * p[2][3] - p[0][3] + (u * p[2][2] - p[0][2]) * height;
    let f = v * p[2][3] - p[1][3] + (v * p[2][2] - p[1][2]) * height;
    let determinant = a * d - b * c;
    if !determinant.is_finite() || determinant.abs() < 1e-10 {
        return None;
    }
    let x = (e * d - b * f) / determinant;
    let y = (a * f - e * c) / determinant;
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

pub fn failed_net_return(court: &CourtTransform, points: &[Option<[f64; 2]>]) -> bool {
    if points.len() > 31 {
        return false;
    }
    descending_below_tape(court, points)
}

fn descending_below_tape(court: &CourtTransform, points: &[Option<[f64; 2]>]) -> bool {
    if points.len() < 3 {
        return false;
    }
    let Some([a, b, c, d]) = court.zones().and_then(|zones| zones.net_surface) else {
        return false;
    };
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx.hypot(dy);
    if length <= 0.01 {
        return false;
    }
    let distance = |p: [f64; 2]| (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / length;
    let ground = distance([(c[0] + d[0]) / 2.0, (c[1] + d[1]) / 2.0]);
    if ground.abs() <= 0.02 {
        return false;
    }
    let below = |p| distance(p) * ground.signum();
    let mut first = None;
    let mut last = None;
    for point in points {
        let Some(p) = *point else { return false };
        if !p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
            return false;
        }
        let along = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (length * length);
        let depth = below(p);
        if !(0.0..=1.0).contains(&along) || depth < 0.005 {
            return false;
        }
        first.get_or_insert(depth);
        last = Some(depth);
    }
    last.zip(first)
        .is_some_and(|(end, start)| end - start >= 0.015)
}

pub fn terminal_below_tape_no_crossing(
    court: &CourtTransform,
    points: &[Option<[f64; 2]>],
    floor_position: [f64; 2],
) -> bool {
    let Some(last) = points.last().copied().flatten() else {
        return false;
    };
    let Some([x, y]) = court.to_court(floor_position) else {
        return false;
    };
    x.abs() <= crate::court_geometry::COURT_LENGTH_M / 2.0
        && y.abs() <= crate::court_geometry::COURT_WIDTH_M / 2.0
        && (last[0] - floor_position[0]).hypot(last[1] - floor_position[1]) <= 0.015
        && descending_below_tape(court, points)
}

pub fn terminal_flight_stayed_on_side(
    court: &CourtTransform,
    points: &[Option<[f64; 2]>],
    floor_position: [f64; 2],
    side: CourtSide,
) -> bool {
    use crate::ball_flight::{fit_projected_ballistic_flight, GRAVITY_HALF};
    if !(25..=91).contains(&points.len()) || points.iter().any(Option::is_none) {
        return false;
    }
    let Some(projection) = court.flight_projection(2.43) else {
        return false;
    };
    let Some(last) = points.last().copied().flatten() else {
        return false;
    };
    if (last[0] - floor_position[0]).hypot(last[1] - floor_position[1]) > 0.006 {
        return false;
    }
    let sign = match side {
        CourtSide::Near => -1.0,
        CourtSide::Far => 1.0,
    };
    let same_half = |x: f64| x * sign >= 0.15;
    let in_court = |[x, y]: [f64; 2]| x.abs() <= 9.0 && y.abs() <= 4.5;
    let Some(floor) = ball_center_footprint(court, floor_position) else {
        return false;
    };
    let Some(last_floor) = ball_center_footprint(court, last) else {
        return false;
    };
    if ![floor, last_floor]
        .into_iter()
        .all(|p| in_court(p) && same_half(p[0]))
    {
        return false;
    }
    let end = points.len() - 1;
    let mut supported = false;
    for first in 0..=4 {
        for last in end.saturating_sub(10).max(first + 24)..=end {
            let segment = &points[first..=last];
            let Some([x, y, z, vx, vy, vz]) = fit_projected_ballistic_flight(
                &projection,
                segment
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| Some((i as f64 / 30.0, (*p)?))),
            ) else {
                continue;
            };
            if !(0.105..=4.5).contains(&z) || vx.hypot(vy) > 20.0 || vz.abs() > 15.0 {
                continue;
            }
            let discriminant = vz * vz + 4.0 * GRAVITY_HALF * (z - 0.105);
            let impact = (vz + discriminant.sqrt()) / (2.0 * GRAVITY_HALF);
            let duration = (last - first) as f64 / 30.0;
            let floor_time = (end - first) as f64 / 30.0;
            if !impact.is_finite()
                || (impact - duration).abs() > 3.0 / 30.0
                || impact < floor_time - 10.0 / 30.0
                || impact > floor_time + 2.0 / 30.0
            {
                continue;
            }
            let landing = [x + vx * impact, y + vy * impact];
            if !in_court(landing) || (landing[0] - floor[0]).hypot(landing[1] - floor[1]) > 1.5 {
                continue;
            }
            let mut error_sq = 0.0;
            let mut valid = true;
            for (i, point) in segment.iter().enumerate() {
                let t = i as f64 / 30.0;
                let xyz = [
                    x + vx * t,
                    y + vy * t,
                    z + vz * t - GRAVITY_HALF * t * t,
                    1.0,
                ];
                let q = projection.map(|row| row.iter().zip(xyz).map(|(a, b)| a * b).sum::<f64>());
                let Some(point) = point else {
                    valid = false;
                    break;
                };
                let error = (q[0] / q[2] - point[0]).hypot(q[1] / q[2] - point[1]);
                if q[2] <= 0.0 || !error.is_finite() || error > 0.035 || xyz[2] < -0.15 {
                    valid = false;
                    break;
                }
                error_sq += error * error;
            }
            if !valid || (error_sq / segment.len() as f64).sqrt() > 0.012 {
                continue;
            }
            if !same_half(x) || !same_half(landing[0]) {
                return false;
            }
            supported = true;
        }
    }
    supported
}

pub fn terminal_loss_landing(
    court: &CourtTransform,
    points: &[Option<[f64; 2]>],
    frame: usize,
) -> Option<([f64; 2], &'static str)> {
    let point = points.get(frame).copied().flatten()?;
    let previous = points.get(frame.checked_sub(6)?)?.as_ref()?;
    if point[1] - previous[1] < 0.015
        || !points
            .get(frame + 1..=frame + 45)?
            .iter()
            .all(Option::is_none)
    {
        return None;
    }
    let landing = court.tentative_landing(point)?;
    matches!(landing, "near_half" | "far_half").then_some((point, landing))
}

pub fn terminal_deflection_winner(
    court: &CourtTransform,
    points: &[Option<[f64; 2]>],
    side: CourtSide,
) -> Option<CourtSide> {
    use crate::ball_flight::{fit_projected_ballistic_departure, GRAVITY_HALF};
    let split = points.iter().position(Option::is_none)?;
    if !(15..=45).contains(&split) {
        return None;
    }
    let resume = split + points[split..].iter().position(Option::is_some)?;
    if !(4..=30).contains(&(resume - split)) {
        return None;
    }
    let finish = points[resume..]
        .iter()
        .position(Option::is_none)
        .map_or(points.len() - 1, |i| resume + i - 1);
    let tail = &points[resume..=finish];
    if !(10..=45).contains(&tail.len()) {
        return None;
    }
    let first = tail[0]?;
    let last = points[finish]?;
    if points[finish + 1..]
        .iter()
        .flatten()
        .any(|p| (p[0] - last[0]).hypot(p[1] - last[1]) > 0.05)
    {
        return None;
    }
    let dx = last[0] - first[0];
    let lateral = tail.windows(2).all(|pair| {
        let [Some(a), Some(b)] = pair else {
            return false;
        };
        (-0.003..=0.045).contains(&((b[0] - a[0]) * dx.signum()))
    });
    if dx.abs() < 0.15
        || dx.abs() < 1.5 * (last[1] - first[1]).abs()
        || !lateral
        || court.to_court(last)?[1].abs() < 5.0
        || last[1] <= first[1]
    {
        return None;
    }
    let projection = court.flight_projection(2.43)?;
    let direction = if side == CourtSide::Near { 1.0 } else { -1.0 };
    let incoming = &points[..split];
    for height in [2.0, 2.4] {
        let [x, y] = image_at_height(court, points[0]?, height)?;
        let samples = || {
            incoming
                .iter()
                .enumerate()
                .filter_map(|(i, p)| Some((i as f64 / 30.0, (*p)?)))
        };
        let [vx, vy, vz] =
            fit_projected_ballistic_departure(&projection, [x, y, height], samples())?;
        if x * direction > -0.5 || vx * direction < 1.0 || vx.hypot(vy) > 25.0 || vz.abs() > 15.0 {
            return None;
        }
        let crossing = -x / vx;
        let z = |t: f64| height + vz * t - GRAVITY_HALF * t * t;
        let impact =
            (vz + (vz * vz + 4.0 * GRAVITY_HALF * (height - 0.105)).sqrt()) / (2.0 * GRAVITY_HALF);
        if crossing * 30.0 >= split as f64
            || z(crossing) < 2.535
            || (y + vy * crossing).abs() > 4.4
            || !(split as f64..=resume as f64).contains(&(impact * 30.0))
            || !(0.5..=8.6).contains(&((x + vx * impact) * direction))
            || (y + vy * impact).abs() > 4.1
        {
            return None;
        }
        let mut error = 0.0;
        for (t, p) in samples() {
            let xyz = [x + vx * t, y + vy * t, z(t), 1.0];
            let q = projection.map(|row| row.iter().zip(xyz).map(|(a, b)| a * b).sum::<f64>());
            let distance = (q[0] / q[2] - p[0]).hypot(q[1] / q[2] - p[1]);
            if q[2] <= 0.0 || !distance.is_finite() || distance > 0.05 {
                return None;
            }
            error += distance * distance;
        }
        if (error / split as f64).sqrt() > 0.025 {
            return None;
        }
        let landing = court.floor_to_image([x + vx * impact, y + vy * impact])?;
        if landing[1] - first[1] < 0.035
            || (first[0] - landing[0]).abs() > 0.25
            || (last[0] - landing[0]) * dx.signum() < 0.18
        {
            return None;
        }
    }
    Some(side)
}

pub fn projected_landing_winner(
    court: &CourtTransform,
    points: &[Option<[f64; 2]>],
    side: CourtSide,
) -> Option<CourtSide> {
    use crate::ball_flight::{fit_projected_ballistic_flight, GRAVITY_HALF};
    use crate::court_geometry::{COURT_LENGTH_M, COURT_WIDTH_M};
    let projection = court.spatial_projection()?;
    let end = points.iter().rposition(Option::is_some)?;
    let path = &points[..=end];
    let last = path[end]?;
    let mut start = end.checked_sub(6)?;
    if last[1] - path[start]?[1] < 0.02 {
        return None;
    }
    let mut top = path[start]?[1];
    let mut bottom = start;
    for i in (0..=start).rev() {
        let y = path[i]?[1];
        if y < top {
            top = y;
            bottom = i;
        } else if y >= path[bottom]?[1] {
            bottom = i;
        } else if path[bottom]?[1] - top > 0.04 && path[bottom]?[1] - y > 0.015 {
            break;
        }
        start = i;
    }
    if path[bottom]?[1] - top > 0.04 {
        start = bottom;
    }
    let arc = &path[start..];
    if !(22..=100).contains(&arc.len()) {
        return None;
    }
    let direction = if side == CourtSide::Far { 1.0 } else { -1.0 };
    let fit = |n: usize| {
        let samples = || {
            arc[..n]
                .iter()
                .enumerate()
                .filter_map(|(i, p)| Some((i as f64 / 30.0, (*p)?)))
        };
        let [x, y, z, vx, vy, vz] = fit_projected_ballistic_flight(&projection, samples())?;
        if !(0.25..=3.9).contains(&z)
            || x * direction < 0.1
            || vx * direction >= -0.5
            || vx.hypot(vy) > 35.0
            || vz.abs() > 16.0
        {
            return None;
        }
        let height = |t: f64| z + vz * t - GRAVITY_HALF * t * t;
        let impact =
            (vz + (vz * vz + 4.0 * GRAVITY_HALF * (z - 0.105)).sqrt()) / (2.0 * GRAVITY_HALF);
        let remaining = impact * 30.0 - (arc.len() - 1) as f64;
        let crossing = -x / vx;
        if !(-1.0..=9.0).contains(&remaining)
            || crossing >= impact
            || height(crossing) < court.estimated_net_height()? + 0.105
            || (y + vy * crossing).abs() > COURT_WIDTH_M / 2.0
        {
            return None;
        }
        let mut error = 0.0;
        for (t, p) in samples() {
            let q = court.project_world([x + vx * t, y + vy * t, height(t)])?;
            let residual = (p[0] - q[0]).hypot(p[1] - q[1]);
            if residual > 0.045 {
                return None;
            }
            error += residual * residual;
        }
        if (error / n as f64).sqrt() > 0.018 {
            return None;
        }
        let a = x + vx * impact;
        let b = y + vy * impact;
        let margin = (COURT_LENGTH_M / 2.0 - a.abs()).min(COURT_WIDTH_M / 2.0 - b.abs());
        if a.abs() < 0.45 || margin.abs() < 0.45 {
            return None;
        }
        Some((a, b, if margin > 0.0 { side } else { opponent(side) }))
    };
    let (a, b, winner) = fit(arc.len())?;
    let (c, d, other) = fit(arc.len() - 4)?;
    (winner == other && (a - c).hypot(b - d) < 0.6).then_some(winner)
}

pub fn opponent(side: CourtSide) -> CourtSide {
    match side {
        CourtSide::Near => CourtSide::Far,
        CourtSide::Far => CourtSide::Near,
    }
}
pub fn winning_side(landing: Option<&str>, last_touch: Option<CourtSide>) -> Option<CourtSide> {
    match landing {
        Some("near_half") => Some(CourtSide::Far),
        Some("far_half") => Some(CourtSide::Near),
        Some("out") | None => last_touch.map(opponent),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hidden_floor_uses_the_final_arc_and_respects_boundaries() {
        let court = CourtTransform::new([[-0.45, 1.0], [0.23, 0.34], [0.67, 0.33], [1.4, 0.94]])
            .unwrap()
            .with_net(Some([[0.01, 0.35], [0.86, 0.33]]))
            .unwrap()
            .with_camera_dimensions([2160, 3840]);
        let flight = |sign: f64, target: f64, lateral: f64| {
            (0..=45)
                .map(|i| {
                    let t = i as f64 / 30.0;
                    let duration = 1.65;
                    let vz = (0.105 - 2.0) / duration + 4.905 * duration;
                    court.project_world([
                        sign * (3.0 - (3.0 + target) * t / duration),
                        lateral * t / duration,
                        2.0 + vz * t - 4.905 * t * t,
                    ])
                })
                .collect::<Vec<_>>()
        };
        for (side, sign) in [(CourtSide::Far, 1.0), (CourtSide::Near, -1.0)] {
            let points = flight(sign, 6.0, 1.0);
            let predict = |p: &[_]| projected_landing_winner(&court, p, side);
            assert_eq!(predict(&points), Some(side));
            assert_eq!(predict(&flight(sign, 10.5, 0.0)), Some(opponent(side)));
            assert_eq!(predict(&flight(sign, 5.0, 5.5)), Some(opponent(side)));
            assert_eq!(predict(&flight(sign, 9.05, 0.0)), None);
            assert_eq!(predict(&points[..28]), None);
            assert_eq!(
                projected_landing_winner(&court, &points, opponent(side)),
                None
            );
            let low = (0..=28)
                .map(|i| {
                    let t = i as f64 / 30.0;
                    court.project_world([
                        sign * (3.0 - 6.0 * t),
                        0.0,
                        1.0 + 4.0 * t - 4.905 * t * t,
                    ])
                })
                .collect::<Vec<_>>();
            assert_eq!(predict(&low), None);
            let mut gap = points.clone();
            gap[31] = None;
            assert_eq!(predict(&gap), None);
            let mut turn = vec![Some([0.3, 0.25]); 20];
            turn.extend_from_slice(&points);
            assert_eq!(predict(&turn), Some(side));
        }
    }
    #[test]
    fn failed_net_return_requires_continuous_downward_below_tape_flight() {
        let court = crate::court_geometry::CourtTransform::new([
            [0.1, 0.9],
            [0.35, 0.3],
            [0.65, 0.3],
            [0.9, 0.9],
        ])
        .unwrap()
        .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
        .unwrap();
        let points = (0..10)
            .map(|i| Some([0.45 + f64::from(i) * 0.002, 0.35 + f64::from(i) * 0.009]))
            .collect::<Vec<_>>();
        assert!(failed_net_return(&court, &points));
        let mut over = points.clone();
        over[4] = Some([0.46, 0.20]);
        assert!(!failed_net_return(&court, &over));
        let mut missing = points.clone();
        missing[4] = None;
        assert!(!failed_net_return(&court, &missing));
        assert!(!failed_net_return(
            &court,
            &points.iter().rev().copied().collect::<Vec<_>>()
        ));
    }

    #[test]
    fn terminal_below_tape_checks_entire_flight_beyond_net_footprint() {
        let court = CourtTransform::new([[0.1, 0.9], [0.35, 0.3], [0.65, 0.3], [0.9, 0.9]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let floor = court.floor_to_image([-4.0, 0.0]).unwrap();
        let points = (0..=35)
            .map(|i| {
                let t = f64::from(i) / 35.0;
                Some([0.55 + (floor[0] - 0.55) * t, 0.31 + (floor[1] - 0.31) * t])
            })
            .collect::<Vec<_>>();
        assert!(terminal_below_tape_no_crossing(&court, &points, floor));
        let mut over = points.clone();
        over[12] = Some([0.5, 0.20]);
        assert!(!terminal_below_tape_no_crossing(&court, &over, floor));
        let mut around = points.clone();
        around[12] = Some([0.9, 0.4]);
        assert!(!terminal_below_tape_no_crossing(&court, &around, floor));
        let mut missing = points.clone();
        missing[12] = None;
        assert!(!terminal_below_tape_no_crossing(&court, &missing, floor));
        assert!(!terminal_below_tape_no_crossing(
            &court,
            &points,
            [0.5, 0.4]
        ));
    }
    use super::*;
    #[test]
    fn missing_finish_requires_crossing_and_lateral_escape() {
        let court = CourtTransform::new([[-0.45, 1.0], [0.23, 0.34], [0.67, 0.33], [1.4, 0.94]])
            .unwrap()
            .with_net(Some([[0.01, 0.35], [0.86, 0.33]]))
            .unwrap();
        let projection = court.flight_projection(2.43).unwrap();
        let flight = |vx: f64, vy: f64| {
            let mut points = vec![None; 90];
            for (i, p) in points.iter_mut().take(21).enumerate() {
                let t = i as f64 / 30.0;
                let xyz = [
                    -2.7 + vx * t,
                    3.5 + vy * t,
                    2.2 + 3.4 * t - 4.905 * t * t,
                    1.0,
                ];
                let q = projection.map(|row| row.iter().zip(xyz).map(|(a, b)| a * b).sum::<f64>());
                *p = Some([q[0] / q[2], q[1] / q[2]]);
            }
            for (i, p) in points[39..65].iter_mut().enumerate() {
                *p = Some([
                    0.28 - i as f64 * 0.01,
                    0.31 + 0.00015 * (i as f64 - 4.0).powi(2),
                ]);
            }
            points
        };
        let mut points = flight(7.2, -4.2);
        let score = |p: &[_]| terminal_deflection_winner(&court, p, CourtSide::Near);
        assert_eq!(score(&points), Some(CourtSide::Near));
        assert_eq!(
            terminal_deflection_winner(&court, &points, CourtSide::Far),
            None
        );
        assert_eq!(score(&flight(2.0, -4.2)), None);
        assert_eq!(score(&flight(7.2, -9.5)), None);
        points[78] = Some([0.055, 0.38]);
        assert_eq!(score(&points), Some(CourtSide::Near));
        points[78] = Some([0.45, 0.38]);
        assert_eq!(score(&points), None);
        points[78] = None;
        points[39..65].fill(Some([0.35, 0.32]));
        assert_eq!(score(&points), None);
        points[39..65].fill(None);
        assert_eq!(score(&points), None);
    }

    #[test]
    fn terminal_flight_distinguishes_same_half_from_crossing_without_net_event() {
        let court = CourtTransform::new([[0.1, 0.9], [0.35, 0.3], [0.65, 0.3], [0.9, 0.9]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let projection = court.flight_projection(2.43).unwrap();
        let flight = |start: f64, end: f64| {
            (0..=30)
                .map(|i| {
                    let t = f64::from(i) / 30.0;
                    let xyz = [
                        start + (end - start) * t,
                        0.5,
                        1.5 + 3.51 * t - 4.905 * t * t,
                        1.0,
                    ];
                    let q =
                        projection.map(|row| row.iter().zip(xyz).map(|(a, b)| a * b).sum::<f64>());
                    Some([q[0] / q[2], q[1] / q[2]])
                })
                .collect::<Vec<_>>()
        };
        let same = flight(-3.0, -0.35);
        assert!(terminal_flight_stayed_on_side(
            &court,
            &same,
            same[30].unwrap(),
            CourtSide::Near
        ));
        assert!(!terminal_flight_stayed_on_side(
            &court,
            &same,
            same[30].unwrap(),
            CourtSide::Far
        ));
        let cross = flight(-3.0, 0.35);
        assert!(!terminal_flight_stayed_on_side(
            &court,
            &cross,
            cross[30].unwrap(),
            CourtSide::Near
        ));
        let mut missing = same.clone();
        missing[15] = None;
        assert!(!terminal_flight_stayed_on_side(
            &court,
            &missing,
            same[30].unwrap(),
            CourtSide::Near
        ));
        assert!(!terminal_flight_stayed_on_side(
            &court,
            &same,
            [0.9, 0.9],
            CourtSide::Near
        ));
    }

    #[test]
    fn terminal_loss_inside_court_scores_as_floor_only_on_descent() {
        let court =
            CourtTransform::new([[0.1, 0.9], [0.35, 0.3], [0.65, 0.3], [0.9, 0.9]]).unwrap();
        for (x, expected) in [(-4.0, "near_half"), (4.0, "far_half")] {
            let at = court.floor_to_image([x, 0.0]).unwrap();
            let mut points = vec![None; 70];
            for i in 0..=6 {
                points[10 + i] = Some([at[0], at[1] - (6 - i) as f64 * 0.008]);
            }
            assert_eq!(
                terminal_loss_landing(&court, &points, 16),
                Some((at, expected))
            );
            points[20] = Some(at);
            assert_eq!(terminal_loss_landing(&court, &points, 16), None);
            points[20] = None;
            points[10] = Some([at[0], at[1] + 0.02]);
            assert_eq!(terminal_loss_landing(&court, &points, 16), None);
        }
        let mut points = vec![None; 70];
        for i in 0..=6 {
            points[10 + i] = Some([0.98, 0.7 - (6 - i) as f64 * 0.008]);
        }
        assert_eq!(terminal_loss_landing(&court, &points, 16), None);
    }

    #[test]
    fn boundary_ball_awards_point_to_opposite_half_not_last_hitter() {
        let court = crate::court_geometry::CourtTransform::new([
            [0.1, 0.2],
            [0.9, 0.2],
            [0.9, 0.8],
            [0.1, 0.8],
        ])
        .unwrap();
        for (x, winner) in [(-3.0, CourtSide::Far), (3.0, CourtSide::Near)] {
            let point = court.floor_to_image([x, -4.5]).unwrap();
            let landing = scoring_landing("line_uncertain", Some(point), Some(&court));
            assert_eq!(
                winning_side(Some(landing), Some(CourtSide::Near)),
                Some(winner)
            );
        }
        assert_eq!(
            scoring_landing("line_uncertain", None, Some(&court)),
            "line_uncertain"
        );
        assert_eq!(
            scoring_landing(
                "line_uncertain",
                court.floor_to_image([0.0, 4.5]),
                Some(&court)
            ),
            "line_uncertain"
        );
        assert_eq!(
            scoring_landing("out", court.floor_to_image([-3.0, -4.5]), Some(&court)),
            "out"
        );
    }

    #[test]
    fn ambiguous_net_footprint_uses_ball_center_height() {
        let court = CourtTransform::new([[0.1, 1.05], [0.38, 0.34], [0.62, 0.34], [0.9, 1.05]])
            .unwrap()
            .with_net(Some([[0.28, 0.325], [0.72, 0.325]]))
            .unwrap();
        let point = court.floor_to_image([0.04, -4.3]).unwrap();
        assert_eq!(
            scoring_landing("line_uncertain", Some(point), Some(&court)),
            "line_uncertain"
        );
        let landing = scoring_landing_with_observed_center(
            "line_uncertain",
            Some(point),
            Some(&court),
            Some(point),
        );
        assert_eq!(landing, "near_half");
        assert_eq!(winning_side(Some(landing), None), Some(CourtSide::Far));
        assert_eq!(
            scoring_landing_with_observed_center(
                "line_uncertain",
                Some(point),
                Some(&court),
                Some([0.8, 0.8])
            ),
            "line_uncertain"
        );
    }

    #[test]
    fn regression_0286_net_footprint_needs_consistent_measured_lower_edge() {
        let court = CourtTransform::new([[0.1, 1.05], [0.38, 0.34], [0.62, 0.34], [0.9, 1.05]])
            .unwrap()
            .with_net(Some([[0.28, 0.325], [0.72, 0.325]]))
            .unwrap();
        let [u, v] = court.floor_to_image([0.12, -1.0]).unwrap();
        assert_eq!(
            scoring_landing_with_observed_box(
                "line_uncertain",
                Some([u, v]),
                Some(&court),
                Some([u - 0.008, v - 0.014, u + 0.008, v + 0.014]),
            ),
            "near_half"
        );
        assert_eq!(
            scoring_landing_with_observed_box(
                "line_uncertain",
                Some([u, v]),
                Some(&court),
                Some([u - 0.001, v - 0.001, u + 0.001, v + 0.001]),
            ),
            "line_uncertain"
        );
    }

    #[test]
    fn rally_score_uses_landing_half_or_last_touch_for_out() {
        assert_eq!(winning_side(Some("near_half"), None), Some(CourtSide::Far));
        assert_eq!(winning_side(Some("far_half"), None), Some(CourtSide::Near));
        assert_eq!(
            winning_side(Some("out"), Some(CourtSide::Near)),
            Some(CourtSide::Far)
        );
        assert_eq!(
            winning_side(Some("out"), Some(CourtSide::Far)),
            Some(CourtSide::Near)
        );
        assert_eq!(winning_side(Some("out"), None), None);
        assert_eq!(
            winning_side(Some("line_uncertain"), Some(CourtSide::Near)),
            None
        );
        assert_eq!(
            winning_side(None, Some(CourtSide::Near)),
            Some(CourtSide::Far)
        );
        assert_eq!(
            winning_side(None, Some(CourtSide::Far)),
            Some(CourtSide::Near)
        );
        assert_eq!(winning_side(None, None), None);
    }
}
