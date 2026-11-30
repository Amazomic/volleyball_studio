use crate::court_geometry::{CourtSide, CourtTransform};

pub const RALLY_SCORE_VERSION: &str = "terminal_last_touch_fallback_v8";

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
    const BALL_RADIUS_M: f64 = 0.105;
    let p = court.flight_projection(2.43)?;
    let a = p[0][0] - u * p[2][0];
    let b = p[0][1] - u * p[2][1];
    let c = p[1][0] - v * p[2][0];
    let d = p[1][1] - v * p[2][1];
    let e = u * p[2][3] - p[0][3] + (u * p[2][2] - p[0][2]) * BALL_RADIUS_M;
    let f = v * p[2][3] - p[1][3] + (v * p[2][2] - p[1][2]) * BALL_RADIUS_M;
    let determinant = a * d - b * c;
    if !determinant.is_finite() || determinant.abs() < 1e-10 {
        return None;
    }
    let x = (e * d - b * f) / determinant;
    let y = (a * f - e * c) / determinant;
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

pub fn failed_net_return(
    court: &CourtTransform,
    points: &[Option<[f64; 2]>],
    interpolated: &[bool],
) -> bool {
    if !(3..=31).contains(&points.len()) || points.len() != interpolated.len() {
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
    let mut measured = 0;
    let mut gap = 0;
    for (point, &estimated) in points.iter().zip(interpolated) {
        let Some(p) = *point else { return false };
        if !p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
            return false;
        }
        let along = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (length * length);
        let depth = below(p);
        if !(0.0..=1.0).contains(&along) || depth < 0.005 {
            return false;
        }
        if estimated {
            gap += 1;
            if gap > 3 {
                return false;
            }
        } else {
            gap = 0;
            measured += 1;
        }
        first.get_or_insert(depth);
        last = Some(depth);
    }
    measured >= 3
        && gap == 0
        && last
            .zip(first)
            .is_some_and(|(end, start)| end - start >= 0.015)
}

pub fn upper_edge_flight(points: &[Option<[f64; 2]>], interpolated: &[bool], frame: usize) -> bool {
    let Some(start) = frame.checked_sub(3) else {
        return false;
    };
    let Some(end) = frame.checked_add(2) else {
        return false;
    };
    let Some([Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)]) = points.get(start..=end)
    else {
        return false;
    };
    if interpolated
        .get(start..=end)
        .is_none_or(|flags| flags.iter().any(|&flag| flag))
    {
        return false;
    }
    let samples = [*a, *b, *c, *d, *e, *f];
    let x_direction = (d[0] - a[0]).signum();
    samples.iter().flatten().all(|v| (0.0..=1.0).contains(v))
        && a[1] - d[1] >= 0.02
        && d[1] <= 0.025
        && e[1] <= 0.01
        && f[1] <= 0.01
        && samples.windows(2).all(|pair| {
            pair[1][1] <= pair[0][1] && (pair[1][0] - pair[0][0]) * x_direction >= -0.002
        })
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
    fn rising_measured_ball_at_upper_edge_is_not_a_player_deflection() {
        let points = [
            Some([0.40, 0.065]),
            Some([0.41, 0.048]),
            Some([0.42, 0.028]),
            Some([0.43, 0.017]),
            Some([0.44, 0.008]),
            Some([0.45, 0.006]),
        ];
        assert!(upper_edge_flight(&points, &[false; 6], 3));
        let mut estimated = [false; 6];
        estimated[4] = true;
        assert!(!upper_edge_flight(&points, &estimated, 3));
        let mut rebound = points;
        rebound[4] = Some([0.44, 0.04]);
        assert!(!upper_edge_flight(&rebound, &[false; 6], 3));
        let mut lateral_rebound = points;
        lateral_rebound[4] = Some([0.39, 0.008]);
        assert!(!upper_edge_flight(&lateral_rebound, &[false; 6], 3));
        assert!(!upper_edge_flight(&points, &[false; 6], 2));
        assert!(!upper_edge_flight(&points, &[false; 6], 4));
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
        let mut interpolated = vec![false; 10];
        interpolated[0] = true;
        interpolated[1] = true;
        assert!(failed_net_return(&court, &points, &interpolated));
        let mut over = points.clone();
        over[4] = Some([0.46, 0.20]);
        assert!(!failed_net_return(&court, &over, &interpolated));
        let mut missing = points.clone();
        missing[4] = None;
        assert!(!failed_net_return(&court, &missing, &interpolated));
        assert!(!failed_net_return(&court, &points, &[true; 10]));
        assert!(!failed_net_return(
            &court,
            &points.iter().rev().copied().collect::<Vec<_>>(),
            &interpolated
        ));
    }

    use super::*;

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
