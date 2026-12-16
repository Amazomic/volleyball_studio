use super::*;
use std::io::Write;

fn fixture(root: &Path) -> (PathBuf, String, String) {
    let path = root.join("fixture.zip");
    let payload = vec![42_u8; 2048];
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    zip.start_file(MEMBER, zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&payload).unwrap();
    zip.finish().unwrap();
    let archive_sha = sha256(&path).unwrap();
    let model_sha = format!("{:x}", Sha256::digest(&payload));
    (path, archive_sha, model_sha)
}

#[test]
fn verified_model_is_not_downloaded_again() {
    let temp = Scratch::new(&std::env::temp_dir()).unwrap();
    let (archive, zip_sha, model_sha) = fixture(&temp.0);
    let target = temp.0.join("models").join("model.onnx");
    install(&target, &zip_sha, &model_sha, |p| {
        fs::copy(&archive, p)?;
        Ok(())
    })
    .unwrap();
    let before = fs::read(&target).unwrap();
    install(&target, &zip_sha, &model_sha, |_| {
        panic!("unexpected download")
    })
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), before);
}

#[test]
fn invalid_archive_leaves_existing_model_untouched() {
    let temp = Scratch::new(&std::env::temp_dir()).unwrap();
    let (archive, _, model_sha) = fixture(&temp.0);
    let target = temp.0.join("model.onnx");
    fs::write(&target, b"previous").unwrap();
    assert!(install(&target, "wrong", &model_sha, |p| {
        fs::copy(&archive, p)?;
        Ok(())
    })
    .is_err());
    assert_eq!(fs::read(&target).unwrap(), b"previous");
}

#[test]
fn invalid_model_leaves_existing_model_untouched() {
    let temp = Scratch::new(&std::env::temp_dir()).unwrap();
    let (archive, zip_sha, _) = fixture(&temp.0);
    let target = temp.0.join("model.onnx");
    fs::write(&target, b"previous").unwrap();
    assert!(install(&target, &zip_sha, "wrong", |p| {
        fs::copy(&archive, p)?;
        Ok(())
    })
    .is_err());
    assert_eq!(fs::read(&target).unwrap(), b"previous");
}

#[test]
fn verified_model_replaces_existing_file() {
    let temp = Scratch::new(&std::env::temp_dir()).unwrap();
    let (archive, zip_sha, model_sha) = fixture(&temp.0);
    let target = temp.0.join("model.onnx");
    fs::write(&target, b"previous").unwrap();
    install(&target, &zip_sha, &model_sha, |p| {
        fs::copy(&archive, p)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(sha256(&target).unwrap(), model_sha);
    assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
}

#[test]
fn shared_archive_installs_both_models_once_and_skips_verified_files() {
    let temp = Scratch::new(&std::env::temp_dir()).unwrap();
    let archive_path = temp.0.join("fixture.zip");
    let payloads = [vec![11_u8; 2048], vec![22_u8; 3072]];
    let mut zip = zip::ZipWriter::new(File::create(&archive_path).unwrap());
    for (spec, payload) in RFDETR_MODELS.iter().zip(&payloads) {
        zip.start_file(spec.member, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(payload).unwrap();
    }
    zip.finish().unwrap();
    let archive_sha = sha256(&archive_path).unwrap();
    let hashes: Vec<_> = payloads
        .iter()
        .map(|p| format!("{:x}", Sha256::digest(p)))
        .collect();
    let root = temp.0.join("models");
    let paths: Vec<_> = RFDETR_MODELS
        .iter()
        .map(|s| root.join(s.filename))
        .collect();
    let models = [
        Model {
            target: &paths[0],
            member: RFDETR_MODELS[0].member,
            sha: &hashes[0],
        },
        Model {
            target: &paths[1],
            member: RFDETR_MODELS[1].member,
            sha: &hashes[1],
        },
    ];
    let download = |p: &Path| {
        fs::copy(&archive_path, p)?;
        Ok(())
    };
    install_models(&root, &models, &archive_sha, download).unwrap();
    assert_eq!(fs::read(&paths[0]).unwrap(), payloads[0]);
    assert_eq!(fs::read(&paths[1]).unwrap(), payloads[1]);
    install_models(&root, &models, &archive_sha, |_| {
        panic!("unexpected download")
    })
    .unwrap();
    fs::remove_file(&paths[1]).unwrap();
    install_models(&root, &models, &archive_sha, download).unwrap();
    assert_eq!(fs::read(&paths[1]).unwrap(), payloads[1]);
}

#[test]
fn invalid_second_member_does_not_replace_first_model() {
    let temp = Scratch::new(&std::env::temp_dir()).unwrap();
    let (archive, zip_sha, model_sha) = fixture(&temp.0);
    let first = temp.0.join("first.onnx");
    let second = temp.0.join("second.onnx");
    fs::write(&first, b"previous").unwrap();
    let models = [
        Model {
            target: &first,
            member: MEMBER,
            sha: &model_sha,
        },
        Model {
            target: &second,
            member: "missing.onnx",
            sha: &model_sha,
        },
    ];
    assert!(install_models(&temp.0, &models, &zip_sha, |p| {
        fs::copy(&archive, p)?;
        Ok(())
    })
    .is_err());
    assert_eq!(fs::read(&first).unwrap(), b"previous");
    assert!(!second.exists());
}
