//! A local clock can have two instants with the same minute, or skip a minute.
//! Check the persisted millisecond boundary seen by the report CLI in each case.
#[cfg(unix)]
#[tokio::test]
async fn local_clock_transitions_select_the_compatible_minute() {
    use codex_pass::report::Store;
    use std::process::Command;

    for (zone, minute, expected) in [
        ("Europe/Berlin", "2026-10-25-02-30", 1_792_891_800_000),
        ("Europe/Berlin", "2026-03-29-02-30", 1_774_747_800_000),
        ("America/New_York", "2026-11-01-01-30", 1_793_511_000_000),
        ("America/New_York", "2026-03-08-02-30", 1_772_951_400_000),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap();
        let mut records = Vec::new();
        for (delta, model) in [
            (-3_600_000, "before"),
            (0, "selected"),
            (3_600_000, "after"),
        ] {
            let record = db
                .begin(model, expected + delta, "responses")
                .await
                .unwrap();
            record.metadata(model, "").await.unwrap();
            records.push(record);
        }
        let output = Command::new(env!("CARGO_BIN_EXE_codex-pass"))
            .env("TZ", zone)
            .args(["req", "--codexpass-sqlite"])
            .arg(dir.path())
            .args(["--time", &format!("{minute},{minute}")])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let logs = stdout.split_once("\nRequest Logs\n").unwrap().1;
        assert!(logs.contains("selected"), "{zone} {minute}: {logs}");
        assert!(!logs.contains("before") && !logs.contains("after"));
    }
}
