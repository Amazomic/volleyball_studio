use std::{ffi::OsString, io, process::Output};
use tokio::process::Command;

fn cuda_args(args: &[OsString]) -> Option<Vec<OsString>> {
    let input = args.iter().position(|arg| arg == "-i")?;
    let mut result = args.to_vec();
    result.splice(
        input..input,
        ["-hwaccel", "cuda", "-hwaccel_device", "0"].map(OsString::from),
    );
    Some(result)
}

pub async fn preferred_video_output(command: &mut Command) -> io::Result<Output> {
    let args: Vec<_> = command.as_std().get_args().map(OsString::from).collect();
    if let Some(args) = cuda_args(&args) {
        let mut gpu = Command::new(command.as_std().get_program());
        gpu.args(args).kill_on_drop(true);
        match gpu.output().await {
            Ok(output) if output.status.success() => return Ok(output),
            Ok(output) => eprintln!(
                "CUDA video decode failed; retrying on CPU: {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(350)
                    .collect::<String>()
            ),
            Err(error) => eprintln!("CUDA video decode unavailable; retrying on CPU: {error}"),
        }
    }
    command.output().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuda_decode_flags_precede_input_and_preserve_filters() {
        let args = [
            "-ss",
            "2",
            "-i",
            "video.mp4",
            "-vf",
            "scale=640:360",
            "pipe:1",
        ]
        .map(OsString::from);
        assert_eq!(
            cuda_args(&args).unwrap(),
            [
                "-ss",
                "2",
                "-hwaccel",
                "cuda",
                "-hwaccel_device",
                "0",
                "-i",
                "video.mp4",
                "-vf",
                "scale=640:360",
                "pipe:1"
            ]
            .map(OsString::from)
        );
    }
}
