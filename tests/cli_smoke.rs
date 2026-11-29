use std::process::Command;

#[test]
fn binaries_run_and_show_usage_without_arguments() {
    for (path, marker) in [
        (env!("CARGO_BIN_EXE_zatboard"), "Usage: zatboard <command>"),
        (
            env!("CARGO_BIN_EXE_zatboard-coordinator"),
            "Usage: zatboard-coordinator <command>",
        ),
    ] {
        let output = Command::new(path).output().expect("binary runs");
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(marker));
    }
}
