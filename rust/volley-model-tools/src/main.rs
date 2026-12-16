use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

const URL: &str = "https://download.openmmlab.com/mmpose/v1/projects/rtmposev1/onnx_sdk/rtmpose-m_simcc-body7_pt-body7_420e-256x192-e48f03d0_20230504.zip";
const ZIP_SHA: &str = "f7fbb6c5c11a1bb70f3d445e4ddec5d144ea89ad5649c081ef976f9b24a0b741";
const MODEL_SHA: &str = "5c0a4bf67953e6d2ac43ce15e77dc9d5d354ae18430a47d2c5963a7bc5683e3c";
const MEMBER: &str = "20230831/rtmpose_onnx/rtmpose-m_simcc-body7_pt-body7_420e-256x192-e48f03d0_20230504/end2end.onnx";
const RFDETR_URL: &str = "https://github.com/Amazomic/volleyball_studio/releases/download/v1.03/Volleyball-Studio-v1.03-models.zip";
const RFDETR_ZIP_SHA: &str = "ca58bad201927d0dfc7f427c40baa9ac1f36d72eaa45df0a6d9102b7224bf35d";
const MAX_SIZE: u64 = 256 * 1024 * 1024;

struct ModelSpec {
    filename: &'static str,
    member: &'static str,
    sha: &'static str,
}

const RFDETR_MODELS: [ModelSpec; 2] = [
    ModelSpec {
        filename: "rf-detr-medium-batch4.onnx",
        member: "models/rf-detr-medium-batch4.onnx",
        sha: "9055ef9b1b76b79412069590654baf913cd173972be4ff4686c1535bb021e1f6",
    },
    ModelSpec {
        filename: "rf-detr-medium-batch8-fp16.onnx",
        member: "models/rf-detr-medium-batch8-fp16.onnx",
        sha: "f6b2a35ee7f157d7f7d7a0d93f5a16e5e32dd05975ab05553464257456057b6e",
    },
];

struct Model<'a> {
    target: &'a Path,
    member: &'a str,
    sha: &'a str,
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path) -> io::Result<Self> {
        let path = parent.join(format!(".volley-model-{}", uuid::Uuid::new_v4()));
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

fn install_models(
    parent: &Path,
    models: &[Model<'_>],
    zip_sha: &str,
    download: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut missing = Vec::new();
    for model in models {
        if model.target.is_file() && sha256(model.target)? == model.sha {
            println!("Model verified: {}", model.target.display());
        } else {
            missing.push(model);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }

    fs::create_dir_all(parent)?;
    let scratch = Scratch::new(parent)?;
    let archive_path = scratch.0.join("models.zip");
    download(&archive_path)?;
    if sha256(&archive_path)? != zip_sha {
        return Err(io::Error::other("Model archive SHA mismatch"));
    }

    let mut archive = zip::ZipArchive::new(File::open(&archive_path)?).map_err(io::Error::other)?;
    let mut staged_models = Vec::new();
    for (index, model) in missing.into_iter().enumerate() {
        let staged = scratch.0.join(format!("{index}.onnx"));
        {
            let mut member = archive.by_name(model.member).map_err(io::Error::other)?;
            let size = member.size();
            if !(1024..=MAX_SIZE).contains(&size) {
                return Err(io::Error::other("Unexpected ONNX model size"));
            }
            let mut file = File::create(&staged)?;
            let copied = io::copy(&mut (&mut member).take(MAX_SIZE + 1), &mut file)?;
            if copied != size {
                return Err(io::Error::other("Unexpected extracted ONNX size"));
            }
            file.sync_all()?;
        }
        if sha256(&staged)? != model.sha {
            return Err(io::Error::other(format!(
                "ONNX SHA mismatch: {}",
                model.target.display()
            )));
        }
        staged_models.push((staged, model.target));
    }
    drop(archive);
    for (staged, target) in staged_models {
        fs::rename(staged, target)?;
        println!("Model installed: {}", target.display());
    }
    Ok(())
}

fn install(
    target: &Path,
    zip_sha: &str,
    model_sha: &str,
    download: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    install_models(
        parent,
        &[Model {
            target,
            member: MEMBER,
            sha: model_sha,
        }],
        zip_sha,
        download,
    )
}

fn download(url: &str, max_time: &str, path: &Path) -> io::Result<()> {
    let executable = if cfg!(windows) { "curl.exe" } else { "curl" };
    println!("Downloading verified model archive: {url}");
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
            max_time,
            "--user-agent",
            "VolleyStudio/1.0",
            "--output",
        ])
        .arg(path)
        .arg(url)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("Model download failed: {status}")));
    }
    Ok(())
}

fn acquire_archive(local: Option<&Path>, url: &str, max_time: &str, path: &Path) -> io::Result<()> {
    match local {
        Some(local) => fs::copy(local, path).map(|_| ()),
        None => download(url, max_time, path),
    }
}

fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut rfdetr = false;
    let mut local_archive = None;
    while let Some(flag) = args.next() {
        if flag == "--repo" {
            root = PathBuf::from(
                args.next()
                    .ok_or_else(|| io::Error::other("Missing --repo path"))?,
            );
        } else if flag == "--rfdetr-batches" {
            rfdetr = true;
        } else if flag == "--archive" {
            local_archive = Some(PathBuf::from(
                args.next()
                    .ok_or_else(|| io::Error::other("Missing --archive path"))?,
            ));
        } else {
            return Err(io::Error::other(
                "Usage: volley-model-tools [--rfdetr-batches] [--repo PATH] [--archive PATH]",
            ));
        }
    }
    let parent = root.join("models");
    if rfdetr {
        let paths = RFDETR_MODELS.map(|spec| parent.join(spec.filename));
        let models = [
            Model {
                target: &paths[0],
                member: RFDETR_MODELS[0].member,
                sha: RFDETR_MODELS[0].sha,
            },
            Model {
                target: &paths[1],
                member: RFDETR_MODELS[1].member,
                sha: RFDETR_MODELS[1].sha,
            },
        ];
        install_models(&parent, &models, RFDETR_ZIP_SHA, |path| {
            acquire_archive(local_archive.as_deref(), RFDETR_URL, "900", path)
        })
    } else {
        install(
            &parent.join("RTMPose-M-Body7.onnx"),
            ZIP_SHA,
            MODEL_SHA,
            |path| acquire_archive(local_archive.as_deref(), URL, "90", path),
        )
    }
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
