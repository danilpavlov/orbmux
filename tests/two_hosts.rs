use std::process::Command;

#[test]
fn agents_exchange_a_remote_finding_across_restart_and_manual_takeover() {
    let result = Command::new("python3")
        .args([
            "examples/two_hosts.py",
            "--binary",
            env!("CARGO_BIN_EXE_orbmux"),
        ])
        .output()
        .expect("starting two-host demo");
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
