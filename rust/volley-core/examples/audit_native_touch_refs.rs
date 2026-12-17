use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn next(reader: &mut impl BufRead, hash: &mut Sha256) -> Result<Option<Value>> {
    let mut raw = Vec::new();
    if reader.read_until(b'\n', &mut raw)? == 0 {
        return Ok(None);
    }
    hash.update(&raw);
    Ok(Some(serde_json::from_slice(&raw)?))
}
fn index(value: &Value) -> Result<u64> {
    value["frame_index"]
        .as_u64()
        .ok_or_else(|| "invalid frame_index".into())
}
fn audit(mut tracks: impl BufRead, mut touches: impl BufRead) -> Result<(Value, bool)> {
    let (mut th, mut ch) = (Sha256::new(), Sha256::new());
    let (mut frames, mut count, mut matched, mut absent, mut no_ball, mut unknown, mut order) =
        (0, 0, 0, 0, 0, 0, 0);
    let mut samples = Vec::new();
    let mut prev = None;
    let mut contact = next(&mut touches, &mut ch)?;
    while let Some(frame) = next(&mut tracks, &mut th)? {
        if index(&frame)? != frames {
            return Err(format!("tracked frame index mismatch at {frames}").into());
        }
        while let Some(c) = contact.as_ref() {
            let f = index(c)?;
            if f > frames {
                break;
            }
            count += 1;
            if prev.is_some_and(|p| f <= p) || f != frames {
                order += 1;
            }
            if frame["selected_ball"].is_null() {
                no_ball += 1;
            }
            let players = frame["tracked_players"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let id = &c["provisional_track_id"];
            if id.is_null() {
                unknown += 1;
            } else if players.iter().any(|p| p.get("track_id") == Some(id)) {
                matched += 1;
            } else {
                absent += 1;
                if samples.len() < 8 {
                    samples.push(json!({"frame":f,"id":id,"frame_players":players.len()}));
                }
            }
            prev = Some(f);
            contact = next(&mut touches, &mut ch)?;
        }
        frames += 1;
    }
    if contact.is_some() {
        return Err("Touch references frame beyond tracked source".into());
    }
    Ok((
        json!({"tracked_frames":frames,"touches":count,"matched_track":matched,"absent_track":absent,
        "no_ball":no_ball,"unknown_player":unknown,"out_of_order":order,"samples":samples,
        "track_sha256":format!("{:x}",th.finalize()),"touch_sha256":format!("{:x}",ch.finalize())}),
        absent + no_ball + order == 0,
    ))
}
fn run(tracked: &Path, touches: &Path) -> Result<bool> {
    let (report, valid) = audit(
        BufReader::new(File::open(tracked)?),
        BufReader::new(File::open(touches)?),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(valid)
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("Usage: audit_native_touch_refs TRACKED.jsonl TOUCH.jsonl".into());
    }
    if !run(Path::new(&args[0]), Path::new(&args[1]))? {
        std::process::exit(1);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_and_invalid_contacts() {
        let frames = b"{\"frame_index\":0,\"selected_ball\":{},\"tracked_players\":[{\"track_id\":7}]}\n{\"frame_index\":1,\"selected_ball\":null}\n";
        let good = b"{\"frame_index\":0,\"provisional_track_id\":7}\n";
        let (r, ok) = audit(&frames[..], &good[..]).unwrap();
        assert!(ok);
        assert_eq!(r["matched_track"], 1);
        assert_eq!(r["track_sha256"], format!("{:x}", Sha256::digest(frames)));
        let bad = b"{\"frame_index\":0,\"provisional_track_id\":8}\n{\"frame_index\":0}\n{\"frame_index\":1}\n";
        let (r, ok) = audit(&frames[..], &bad[..]).unwrap();
        assert!(!ok);
        assert_eq!(r["absent_track"], 1);
        assert_eq!(r["no_ball"], 1);
        assert_eq!(r["out_of_order"], 1);
        assert_eq!(r["unknown_player"], 2);
    }
    #[test]
    fn rejects_past_end() {
        assert!(audit(&b""[..], &b"{\"frame_index\":1}\n"[..]).is_err());
    }
}
