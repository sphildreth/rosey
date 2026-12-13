use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn rosey_command(config_dir: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rosey-cli"));
    command.env("XDG_CONFIG_HOME", config_dir.path());
    command.env("APPDATA", config_dir.path());
    command
}

fn run(config_dir: &TempDir, args: &[&str]) -> Output {
    rosey_command(config_dir).args(args).output().expect("failed to run rosey CLI")
}

fn write_movie_tree(media_root: &Path) {
    let movie_dir = media_root.join("The Matrix (1999)");
    fs::create_dir_all(&movie_dir).unwrap();
    fs::write(movie_dir.join("The Matrix (1999).mkv"), b"video").unwrap();
    fs::write(
        movie_dir.join("movie.nfo"),
        b"<movie><title>The Matrix</title><year>1999</year><tmdbid>603</tmdbid></movie>",
    )
    .unwrap();
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

#[test]
fn run_json_output_is_valid_json_and_contains_shows_array() {
    let temp = TempDir::new().unwrap();
    let media = temp.path().join("media");
    let movies = temp.path().join("movies");
    let tv = temp.path().join("tv");
    write_movie_tree(&media);

    let output = run(
        &temp,
        &[
            "run",
            &path_string(&media),
            "--movies-target",
            &path_string(&movies),
            "--tv-target",
            &path_string(&tv),
            "--dry-run",
            "--json",
        ],
    );

    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("run --json must emit only valid JSON");
    assert_eq!(parsed["dry_run"], serde_json::Value::Bool(true));
    assert!(parsed["tv_shows"].is_array());
    assert!(parsed["errors"].as_array().unwrap().is_empty());
}

#[test]
fn conflicting_dry_run_flags_are_rejected() {
    let temp = TempDir::new().unwrap();
    let media = temp.path().join("media");
    write_movie_tree(&media);

    let output = run(&temp, &["run", &path_string(&media), "--dry-run", "--no-dry-run"]);

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot be used with"), "stderr: {stderr}");
}

#[test]
fn missing_identify_path_exits_nonzero() {
    let temp = TempDir::new().unwrap();
    let missing = temp.path().join("does-not-exist.mkv");

    let output = run(&temp, &["identify", &path_string(&missing), "--json"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not exist"));
}

#[test]
fn live_move_without_target_root_refuses_self_move() {
    let temp = TempDir::new().unwrap();
    let media = temp.path().join("media");
    let tv = temp.path().join("tv");
    write_movie_tree(&media);

    let output = run(
        &temp,
        &[
            "run",
            &path_string(&media),
            "--tv-target",
            &path_string(&tv),
            "--confidence",
            "0",
            "--no-dry-run",
            "--json",
        ],
    );

    assert_eq!(output.status.code(), Some(1));
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("run --json must stay valid JSON");
    let errors = parsed["errors"].as_array().expect("errors array");
    assert!(
        errors
            .iter()
            .any(|error| error.as_str().unwrap_or("").contains("destination equals source")),
        "errors: {errors:?}"
    );
    assert!(media.join("The Matrix (1999)/The Matrix (1999).mkv").exists());
}

#[test]
fn cache_stats_json_is_valid() {
    let temp = TempDir::new().unwrap();

    let output = run(&temp, &["cache", "stats", "--json"]);

    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(parsed["total"].is_number());
}
