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
