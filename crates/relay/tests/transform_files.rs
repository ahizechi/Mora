// e2e: runs the streamshift binary on real FLV files.
use std::fs;
use std::path::Path;
use std::process::Command;

const EMPTY_FLV: &[u8] = b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00";

fn transform(input: &Path, output: &Path) -> bool {
    Command::new(env!("CARGO_BIN_EXE_streamshift"))
        .arg("transform")
        .arg("--input")
        .arg(input)
        .arg("--output")
        .arg(output)
        .output()
        .expect("run the offline transform")
        .status
        .success()
}

#[test]
fn an_output_alias_cannot_destroy_the_input_recording() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.flv");
    let alias = dir.path().join("other-name.flv");
    fs::write(&input, EMPTY_FLV).unwrap();
    fs::hard_link(&input, &alias).unwrap();

    for output in [&input, &alias] {
        assert!(!transform(&input, output));
        assert_eq!(fs::read(&input).unwrap(), EMPTY_FLV);
        assert_eq!(fs::read(output).unwrap(), EMPTY_FLV);
    }
}

#[test]
fn only_a_complete_transform_replaces_the_previous_output() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.flv");
    let output = dir.path().join("output.flv");
    let mut partial = EMPTY_FLV.to_vec();
    partial.extend_from_slice(&[9, 0]);
    fs::write(&input, partial).unwrap();
    fs::write(&output, b"previous recording").unwrap();

    assert!(!transform(&input, &output));
    assert_eq!(fs::read(&output).unwrap(), b"previous recording");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

    fs::write(&input, EMPTY_FLV).unwrap();
    assert!(transform(&input, &output));
    assert_eq!(fs::read(&output).unwrap(), EMPTY_FLV);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}
