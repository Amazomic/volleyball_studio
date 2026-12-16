use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

const URL: &str = "https://download.openmmlab.com/mmpose/v1/projects/rtmposev1/onnx_sdk/rtmpose-m_simcc-body7_pt-body7_420e-256x192-e48f03d0_20230504.zip";
const ZIP_SHA: &str = "f7fbb6c5c11a1bb70f3d445e4ddec5d144ea89ad5649c081ef976f9b24a0b741";
const MODEL_SHA: &str = "5c0a4bf67953e6d2ac43ce15e77dc9d5d354ae18430a47d2c5963a7bc5683e3c";
const MEMBER: &str = "20230831/rtmpose_onnx/rtmpose-m_simcc-body7_pt-body7_420e-256x192-e48f03d0_20230504/end2end.onnx";
const MAX_SIZE: u64 = 256 * 1024 * 1024;

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path) -> io::Result<Self> {
        let path = parent.join(format!(".rtmpose-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn install(
    target: &Path,
    zip_sha: &str,
    model_sha: &str,
    download: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if target.is_file() && sha256(target)? == model_sha {
        println!("RTMPose verified: {}", target.display());
        return Ok(());
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let scratch = Scratch::new(parent)?;
    let archive_path = scratch.0.join("model.zip");
    download(&archive_path)?;
    if sha256(&archive_path)? != zip_sha {
        return Err(io::Error::other("RTMPose archive SHA mismatch"));
    }
    let staged = scratch.0.join("model.onnx");
    {
        let mut archive =
            zip::ZipArchive::new(File::open(&archive_path)?).map_err(io::Error::other)?;
        let mut member = archive.by_name(MEMBER).map_err(io::Error::other)?;
        let size = member.size();
        if !(1024..=MAX_SIZE).contains(&size) {
            return Err(io::Error::other("Unexpected RTMPose size"));
        }
        let mut file = File::create(&staged)?;
        let copied = io::copy(&mut (&mut member).take(MAX_SIZE + 1), &mut file)?;
        if copied != size {
            return Err(io::Error::other("Unexpected RTMPose extracted size"));
        }
        file.sync_all()?;
    }
    if sha256(&staged)? != model_sha {
        return Err(io::Error::other("RTMPose ONNX SHA mismatch"));
    }
    fs::rename(&staged, target)?;
    println!("RTMPose installed: {}", target.display());
    Ok(())
}

fn download(path: &Path) -> io::Result<()> {
    let executable = if cfg!(windows) { "curl.exe" } else { "curl" };
    let status = Command::new(executable)
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "90",
            "--user-agent",
            "VolleyStudio/1.0",
            "--output",
        ])
        .arg(path)
        .arg(URL)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "RTMPose download failed: {status}"
        )));
    }
    Ok(())
}

fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = match args.next() {
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
        Some(flag) if flag == "--repo" => PathBuf::from(
            args.next()
                .ok_or_else(|| io::Error::other("Missing --repo path"))?,
        ),
        _ => return Err(io::Error::other("Usage: volley-model-tools [--repo PATH]")),
    };
    if args.next().is_some() {
        return Err(io::Error::other("Usage: volley-model-tools [--repo PATH]"));
    }
    install(
        &root.join("models/RTMPose-M-Body7.onnx"),
        ZIP_SHA,
        MODEL_SHA,
        download,
    )
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
