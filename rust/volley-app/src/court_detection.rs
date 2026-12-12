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
use volley_core::court_detection::detect_frame;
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

fn signature_pixels(rgb: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut resized = Vec::with_capacity(640 * 360 * 3);
    for y in 0..360 {
        for x in 0..640 {
            let i = (y * height / 360 * width + x * width / 640) * 3;
            resized.extend_from_slice(&rgb[i..i + 3]);
        }
    }
    resized
}

pub(crate) async fn detect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DetectionRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !req.start_sec.is_finite() || !(0.0..=172800.0).contains(&req.start_sec) {
        return Err(storage::bad_request("Invalid calibration sample time"));
    }
    let source = crate::video_edits::calibration_source(&state, &req.project_id, &req.video)?;
    let dimensions = volley_media::probe(&source).map_err(storage::bad_request)?;
    let aspect_ratio = dimensions.width as f64 / dimensions.height as f64;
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
        .args(["-ss", &format!("{:.6}", req.start_sec)])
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
    let result = detect_frame(pixels, width, height);
    if result.is_none() {
        if let Some(mut learned) = crate::training_samples::match_court(
            &state,
            &signature_pixels(pixels, width, height),
            aspect_ratio,
        ) {
            if let Ok(corners) = serde_json::from_value::<[[f64; 2]; 4]>(learned["court"].clone()) {
                let net = serde_json::from_value::<Option<[[f64; 2]; 2]>>(learned["net"].clone())
                    .unwrap_or(None);
                learned["zones"] = zone_response(corners, net);
            }
            learned["sampled_frames"] = json!(1);
            learned["supporting_frames"] = json!(0);
            learned["sample_time_sec"] = json!(req.start_sec);
            learned["review_required"] = json!(true);
            learned["message"]=json!("Найден похожий ранее размеченный ракурс. Проверьте углы и сетку перед сохранением.");
            return Ok(Json(learned));
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
