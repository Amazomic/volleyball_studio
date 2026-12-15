//! Single source-video frame; pure Rust CPU geometry detection.
//! Detection is advisory: a user confirms/adjusts it in the editor.
use crate::{
    storage::{self, ApiResult},
    AppState,
};
use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{process::Stdio, sync::Arc, time::Duration};
use volley_core::court_detection::{combine_frames, detect_frame, CourtDetection};
use volley_core::court_geometry::CourtTransform;

fn zone_response(corners: [[f64; 2]; 4], net: Option<[[f64; 2]; 2]>) -> Value {
    CourtTransform::new(corners)
        .and_then(|t| t.with_net(net))
        .ok()
        .and_then(|t| t.zones())
        .map_or(Value::Null, |zones| json!(zones))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DetectionRequest {
    project_id: String,
    video: String,
    #[serde(default)]
    start_sec: f64,
}

fn frame_output_args() -> [&'static str; 10] {
    [
        "-frames:v",
        "1",
        "-vf",
        "scale=1280:1280:force_original_aspect_ratio=decrease:force_divisible_by=2,format=rgb24",
        "-f",
        "image2pipe",
        "-vcodec",
        "ppm",
        "-pix_fmt",
        "rgb24",
    ]
}

fn decode_ppm(bytes: &[u8]) -> Result<(&[u8], usize, usize), String> {
    if bytes.is_empty() {
        return Err("empty FFmpeg stdout".to_owned());
    }
    let mut parts = bytes.splitn(4, |&b| b == b'\n');
    let magic = parts
        .next()
        .ok_or_else(|| "missing PPM magic header".to_owned())?;
    if magic != b"P6" {
        return Err(format!(
            "expected PPM P6 magic header, got {:?}",
            String::from_utf8_lossy(magic)
        ));
    }
    let dimensions_line = parts
        .next()
        .ok_or_else(|| "missing PPM dimensions line".to_owned())?;
    let dimensions_line = std::str::from_utf8(dimensions_line)
        .map_err(|error| format!("PPM dimensions line is not valid UTF-8: {error}"))?;
    let mut dimensions = dimensions_line.split_ascii_whitespace();
    let width_token = dimensions
        .next()
        .ok_or_else(|| "missing PPM width token".to_owned())?;
    let width = width_token
        .parse::<usize>()
        .map_err(|_| format!("invalid PPM width token {width_token:?}"))?;
    let height_token = dimensions
        .next()
        .ok_or_else(|| "missing PPM height token".to_owned())?;
    let height = height_token
        .parse::<usize>()
        .map_err(|_| format!("invalid PPM height token {height_token:?}"))?;
    if let Some(extra) = dimensions.next() {
        return Err(format!(
            "unexpected token in PPM dimensions line: {extra:?}"
        ));
    }
    if !(1..=1280).contains(&width) || !(1..=1280).contains(&height) {
        return Err(format!(
            "unsupported frame dimensions {width}x{height}; each dimension must be between 1 and 1280"
        ));
    }
    let max_value = parts
        .next()
        .ok_or_else(|| "missing PPM max channel value line".to_owned())?;
    if max_value != b"255" {
        return Err(format!(
            "expected PPM max channel value 255, got {:?}",
            String::from_utf8_lossy(max_value)
        ));
    }
    let pixels = parts
        .next()
        .ok_or_else(|| "missing PPM pixel payload".to_owned())?;
    let expected_bytes = width
        .checked_mul(height)
        .and_then(|count| count.checked_mul(3))
        .ok_or_else(|| format!("RGB24 pixel byte count overflow for {width}x{height}"))?;
    if pixels.len() != expected_bytes {
        return Err(format!(
            "pixel payload size mismatch for {width}x{height} RGB24: expected {expected_bytes} bytes, got {}",
            pixels.len()
        ));
    }
    Ok((pixels, width, height))
}

fn ffmpeg_output_diagnostics(exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> String {
    let exit_status = exit_code.map_or_else(|| "no exit code".to_owned(), |code| code.to_string());
    let stderr = String::from_utf8_lossy(stderr);
    let stderr = stderr.trim();
    let mut stderr_summary = stderr.chars().take(512).collect::<String>();
    if stderr.chars().count() > 512 {
        stderr_summary.push('…');
    }
    if stderr_summary.is_empty() {
        stderr_summary.push_str("<empty>");
    }
    let stdout_prefix = stdout
        .iter()
        .take(24)
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    let stdout_prefix = if stdout_prefix.is_empty() {
        "<empty>".to_owned()
    } else {
        stdout_prefix
    };
    format!(
        "FFmpeg exit_code={exit_status}; stdout_bytes={}; stdout_prefix_hex={stdout_prefix}; stderr={stderr_summary}",
        stdout.len()
    )
}

async fn detect_at(
    source: &std::path::Path,
    start_sec: f64,
) -> Result<Option<CourtDetection>, storage::ApiError> {
    if !start_sec.is_finite() || !(0.0..=172800.0).contains(&start_sec) {
        return Err(storage::bad_request("Invalid calibration sample time"));
    }
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "2",
        ])
        .args(["-ss", &format!("{start_sec:.6}")])
        .arg("-i")
        .arg(source)
        .args(frame_output_args())
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(
        Duration::from_secs(35),
        volley_media::ffmpeg_gpu::preferred_video_output(&mut command),
    )
    .await
    .map_err(|_| storage::bad_request("Court frame extraction timed out"))?
    .map_err(|e| storage::bad_request(format!("FFmpeg unavailable: {e}")))?;
    if !output.status.success() {
        return Err(storage::bad_request(format!(
            "Unable to decode calibration frame: {}",
            ffmpeg_output_diagnostics(output.status.code(), &output.stdout, &output.stderr)
        )));
    }
    let (pixels, width, height) = decode_ppm(&output.stdout).map_err(|reason| {
        storage::bad_request(format!(
            "Invalid decoded court frame: {reason}; {}",
            ffmpeg_output_diagnostics(output.status.code(), &output.stdout, &output.stderr)
        ))
    })?;
    Ok(detect_frame(pixels, width, height))
}

pub(crate) async fn detect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DetectionRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    let source = crate::video_edits::calibration_source(&state, &req.project_id, &req.video)?;
    let result = detect_at(&source, req.start_sec).await?;
    Ok(Json(match result {
        Some(c) => json!({"detected":true,"court":c.court,"net":c.net,
            "zones":zone_response(c.court,c.net),"confidence":c.confidence,
            "sampled_frames":1,"supporting_frames":1,"sample_time_sec":req.start_sec,
            "weak_consensus":false,"temporal_composite":false,"inferred":c.inferred,"review_required":true}),
        None => json!({"detected":false,"court":[],"net":null,"zones":null,
            "sampled_frames":1,"supporting_frames":0,"sample_time_sec":req.start_sec,
            "message":"Не удалось уверенно выделить границы площадки на выбранном кадре. Выберите более четкий момент видео или отметьте углы вручную"}),
    }))
}

fn automatic_geometry(frames: &[CourtDetection]) -> Option<CourtDetection> {
    let result = combine_frames(frames)?;
    let net = result.net?;
    let transform = CourtTransform::new(result.court)
        .ok()?
        .with_net(Some(net))
        .ok()?;
    volley_core::rally_reconstruction::serve_flight::ServeFlightDetector::new(&transform)?;
    Some(result)
}

pub(crate) async fn automatic_calibration(
    state: Arc<AppState>,
    project_id: &str,
    video: &str,
    duration_sec: f64,
    cancelled: impl Fn() -> bool,
) -> Result<Value, String> {
    let reason = |error: storage::ApiError| {
        error.1 .0["error"]
            .as_str()
            .unwrap_or("Court calibration error")
            .to_owned()
    };
    let source =
        crate::video_edits::calibration_source(&state, project_id, video).map_err(reason)?;
    let mut frames = Vec::new();
    for fraction in [0.1, 0.3, 0.5, 0.7, 0.9] {
        if cancelled() {
            return Err("cancelled".into());
        }
        if let Some(frame) = detect_at(&source, duration_sec * fraction)
            .await
            .map_err(reason)?
        {
            frames.push(frame);
        }
    }
    if cancelled() {
        return Err("cancelled".into());
    }
    let geometry = automatic_geometry(&frames)
        .ok_or("Не удалось автоматически определить достоверную геометрию поля и сетки")?;
    let edit = serde_json::from_value(json!({
        "project_id":project_id,"video":video,"trim_start_sec":0.0,"trim_end_sec":null,
        "court":geometry.court,"net":geometry.net,"geometry_source":"automatic"
    }))
    .map_err(|error| format!("Automatic court calibration: {error}"))?;
    let _ = crate::video_edits::set(State(state.clone()), HeaderMap::new(), Json(edit))
        .await
        .map_err(reason)?;
    let revision =
        crate::video_edits::require_court_revision(&state, project_id, video).map_err(reason)?;
    Ok(
        json!({"court_revision":revision,"court":geometry.court,"net":geometry.net,
        "confidence":geometry.confidence,"detected_frames":geometry.frames_considered,"inferred":geometry.inferred}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_geometry_requires_existing_multi_frame_consensus_and_net_projection() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
            ]
        };
        let frame = CourtDetection {
            court: [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
            net: Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)),
            confidence: 0.8,
            frames_considered: 1,
            inferred: false,
        };
        assert!(automatic_geometry(&[frame.clone(), frame.clone()]).is_none());
        let frames = vec![frame.clone(); 3];
        let result = automatic_geometry(&frames).expect("existing consensus and net");
        let canonical = combine_frames(&frames).unwrap();
        assert_eq!(result.court, canonical.court);
        assert_eq!(result.net, canonical.net);
        let no_net = CourtDetection { net: None, ..frame };
        assert!(automatic_geometry(&vec![no_net; 3]).is_none());
    }

    #[test]
    fn zones_are_derived_without_fabricating_unobserved_net() {
        let corners = [[0.1, 0.8], [0.35, 0.2], [0.7, 0.2], [0.95, 0.8]];
        let without = zone_response(corners, None);
        assert!(without["near_half"].is_array());
        assert!(without["far_half"].is_array());
        assert!(without.get("net_surface").is_none());
        let with = zone_response(corners, Some([[0.2, 0.4], [0.8, 0.4]]));
        assert!(with["net_surface"].is_array());
    }

    #[test]
    fn single_frame_preserves_portrait_dimensions_and_rejects_multiple_frames() {
        let args = frame_output_args();
        assert_eq!(args[0..2], ["-frames:v", "1"]);
        assert!(args[3].contains("force_original_aspect_ratio=decrease"));
        let ppm = b"P6\n1 2\n255\n\x00\x0a\xff\x01\x02\x03";
        let (pixels, w, h) = decode_ppm(ppm).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(pixels, &ppm[11..]);
        assert!(decode_ppm(&[ppm.as_slice(), ppm.as_slice()].concat()).is_err());
    }

    #[test]
    fn decode_ppm_reports_empty_ffmpeg_output() {
        assert_eq!(decode_ppm(b"").unwrap_err(), "empty FFmpeg stdout");
    }

    #[test]
    fn decode_ppm_reports_invalid_magic_header() {
        let error = decode_ppm(b"GIF89a\n1 1\n255\n\x00\x00\x00").unwrap_err();
        assert_eq!(error, "expected PPM P6 magic header, got \"GIF89a\"");
    }

    #[test]
    fn decode_ppm_reports_missing_dimensions_line() {
        assert_eq!(
            decode_ppm(b"P6").unwrap_err(),
            "missing PPM dimensions line"
        );
    }

    #[test]
    fn decode_ppm_reports_invalid_width_token() {
        assert_eq!(
            decode_ppm(b"P6\nwide 1\n255\n").unwrap_err(),
            "invalid PPM width token \"wide\""
        );
    }

    #[test]
    fn decode_ppm_reports_unsupported_dimensions() {
        assert_eq!(
            decode_ppm(b"P6\n1281 1\n255\n").unwrap_err(),
            "unsupported frame dimensions 1281x1; each dimension must be between 1 and 1280"
        );
    }

    #[test]
    fn decode_ppm_reports_invalid_max_channel_value() {
        assert_eq!(
            decode_ppm(b"P6\n1 1\n16\n\x00\x00\x00").unwrap_err(),
            "expected PPM max channel value 255, got \"16\""
        );
    }

    #[test]
    fn decode_ppm_reports_pixel_payload_size_mismatch() {
        assert_eq!(
            decode_ppm(b"P6\n1 1\n255\n\x00\x00").unwrap_err(),
            "pixel payload size mismatch for 1x1 RGB24: expected 3 bytes, got 2"
        );
    }

    #[test]
    fn ffmpeg_output_diagnostics_include_exit_code_and_stderr() {
        assert_eq!(
            ffmpeg_output_diagnostics(Some(7), b"P6", b"decode failed"),
            "FFmpeg exit_code=7; stdout_bytes=2; stdout_prefix_hex=50 36; stderr=decode failed"
        );
    }
}
