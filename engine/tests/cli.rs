use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn publishes_only_successful_transfers_and_preserves_existing_files() {
    let dir = std::env::temp_dir().join(format!("linuxidm-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Stand in for curl so the test works offline, even for a mid-transfer failure.
    let curl = dir.join("curl");
    fs::write(&curl, "#!/bin/sh\nprintf 'hello'\nexit \"$STATUS\"\n").unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |status: &str| {
        Command::new(env!("CARGO_BIN_EXE_linuxidm"))
            .current_dir(&dir)
            .env("PATH", &dir)
            .env("STATUS", status)
            .arg("https://example.org/file.txt")
            .output()
            .unwrap()
            .status
            .success()
    };
    let output = dir.join("file.txt");
    let part = dir.join("file.txt.part");
    assert!(!run("18"));
    assert!(!output.exists());
    assert!(!part.exists());

    fs::write(&part, "in progress").unwrap();
    assert!(!run("0"));
    assert_eq!(fs::read_to_string(&part).unwrap(), "in progress");
    fs::remove_file(&part).unwrap();

    assert!(run("0"));
    assert_eq!(fs::read_to_string(&output).unwrap(), "hello");
    assert!(!part.exists());
    fs::write(&output, "keep me").unwrap();
    assert!(!run("0"));
    assert_eq!(fs::read_to_string(&output).unwrap(), "keep me");
    fs::remove_dir_all(dir).unwrap();
}
