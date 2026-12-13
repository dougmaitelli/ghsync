use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn invoke(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ghsync"))
        .current_dir(dir)
        .args(args)
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .unwrap()
}

#[test]
fn default_file_only_in_current_directory_and_explicit_paths_win() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let sub = root.join("nested");
    fs::create_dir(&sub).unwrap();
    fs::write(root.join("ghsync.yaml"), "version: 1\nstandard: {}\n").unwrap();
    fs::write(sub.join("other.yml"), "version: 1\nstandard: {}\n").unwrap();
    assert!(invoke(root, &["validate"]).status.success());
    let missing = invoke(&sub, &["validate"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--file"));
    fs::write(sub.join("ghsync.yaml"), "version: 99\nstandard: {}\n").unwrap();
    assert!(invoke(&sub, &["validate", "--file", "other.yml"])
        .status
        .success());
    assert!(!invoke(&sub, &["validate"]).status.success());
    let no_targets = invoke(root, &["plan"]);
    assert_eq!(no_targets.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&no_targets.stderr).contains("no targets"));
    let existing = invoke(root, &["capture", "acme/source"]);
    assert_eq!(existing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&existing.stderr).contains("already exists"));
    assert_eq!(
        fs::read_to_string(root.join("ghsync.yaml")).unwrap(),
        "version: 1\nstandard: {}\n"
    );
}
