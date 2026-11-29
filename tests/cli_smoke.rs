use std::process::Command;

#[test]
fn binaries_run_and_show_usage() {
    let cli = Command::new(env!("CARGO_BIN_EXE_zatboard"))
        .output()
        .expect("cli runs");
    assert!(!cli.status.success());
    assert!(String::from_utf8_lossy(&cli.stderr).contains("Usage: zatboard <command>"));

    let coordinator = Command::new(env!("CARGO_BIN_EXE_zatboard-coordinator"))
        .output()
        .expect("coordinator runs");
    assert!(coordinator.status.success());
    let stdout = String::from_utf8_lossy(&coordinator.stdout);
    assert!(stdout.contains("Usage:"));
    assert!(stdout.contains("zatboard-coordinator init"));
}
