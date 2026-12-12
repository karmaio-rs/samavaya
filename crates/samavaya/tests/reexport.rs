//! Every macro works when an app reaches samavaya only through another crate's re-export, or
//! under a renamed dependency (decision 0019): `cargo check` on the apps in `tests/reexport/`.

use std::process::Command;

#[test]
fn macros_work_through_a_reexport_and_a_rename() {
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/reexport/Cargo.toml");
    let target = concat!(env!("CARGO_TARGET_TMPDIR"), "/reexport");
    let output = Command::new(env!("CARGO"))
        .args([
            "check",
            "--quiet",
            "--offline",
            "--workspace",
            "--manifest-path",
            manifest,
        ])
        .env("CARGO_TARGET_DIR", target)
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "the re-export fixtures don't compile:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
