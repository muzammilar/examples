use std::process::Command;

fn diagnostic(args: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_s3-workload"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{args:?}");
    assert!(result.stdout.is_empty(), "{args:?}");
    String::from_utf8(result.stderr).unwrap()
}

#[test]
fn fallback_lists_each_supported_command_once() {
    let usage = diagnostic(&[]);
    let mut labels = usage
        .trim()
        .strip_prefix("use ")
        .unwrap()
        .split('|')
        .collect::<Vec<_>>();
    labels.sort_unstable();
    assert_eq!(
        labels,
        [
            "archive",
            "benchmark",
            "churn",
            "churn-writer",
            "confirm-absent",
            "correctness-smoke",
            "create",
            "drop",
            "expected",
            "garage-audit",
            "probe",
            "proxy-audit",
            "publication-inventory",
            "rustfs-audit",
            "rustfs-heal",
            "seaweed-audit",
            "seaweed-bytes",
            "seed",
            "test",
            "verify",
            "verify-healthy",
        ]
    );
    assert_eq!(diagnostic(&["unknown-command"]), usage);
    assert_eq!(diagnostic(&["--help"]), usage);
    assert_eq!(diagnostic(&["proxy-audit", "backend"]), usage);
}

#[test]
fn audit_requires_exactly_one_supported_mode() {
    for label in ["garage-audit", "rustfs-audit", "seaweed-audit"] {
        let usage = format!("use {label} snapshot|wait\n");
        assert_eq!(diagnostic(&[label]), usage);
        assert_eq!(diagnostic(&[label, "unknown-mode"]), usage);
        assert_eq!(diagnostic(&[label, "wait", "extra-argument"]), usage);
    }
}
