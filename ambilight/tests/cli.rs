//! End-to-end tests of the binary: exit codes and shutdown timing. Loopback only.
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_ambilight");
const SECRET: &str = "S3cr3tK3yS3cr3tK";

fn tmp(name: &str, content: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("amb-cli-{}-{name}", std::process::id()));
    std::fs::write(&p, content).unwrap();
    p
}

fn config(ip: &str, key_line: &str) -> String {
    format!(
        "[strip]\nip = \"{ip}\"\ndev_id = \"bf9a44fcc06e3677cdgltz\"\n{key_line}\n\
         [[layout]]\nedge = \"top\"\ncount = 4\nfrom = \"left\"\n"
    )
}

/// Defect 12: every config load/validation error exits with EX_CONFIG (78), without the key.
#[test]
fn config_errors_exit_78_without_secret() {
    let cases = [
        ("broken", config("1.2.3.4", &format!("local_key = \"{SECRET}"))),
        ("badtype", config("1.2.3.4", &format!("local_key = [\"{SECRET}\"]"))),
        ("invalid", config("1.2.3.4", "local_key = \"short\"")),
        ("badip", config("not-an-ip", &format!("local_key = \"{SECRET}\""))),
    ];
    let missing = std::env::temp_dir().join("amb-cli-does-not-exist.toml");
    let mut paths: Vec<PathBuf> = cases.iter().map(|(n, c)| tmp(n, c)).collect();
    paths.push(missing);
    for path in &paths {
        for args in [vec!["check-config"], vec!["run", "--source", "pattern"], vec!["calibrate"]] {
            let out = Command::new(BIN).arg("--config").arg(path).args(&args).output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(78), "{path:?} {args:?}: {stderr}");
            assert!(!stderr.contains("S3cr3t"), "{path:?} {args:?}: {stderr}");
        }
    }
    for p in &paths {
        let _ = std::fs::remove_file(p);
    }
}

/// Defect 11 (+2): SIGTERM during start-up with an unreachable strip must end the process
/// within systemd's TimeoutStopSec=5, not after the old ~19 s handshake series.
#[test]
fn sigterm_during_startup_exits_within_5s() {
    // 127.0.0.1:40001 with nobody listening: handshakes time out, nothing leaves the host.
    let cfg = tmp("run", &config("127.0.0.1", "local_key = \"0123456789abcdef\""));
    let timer = std::env::temp_dir().join(format!("amb-cli-{}-timer", std::process::id()));
    let mut child = Command::new(BIN)
        .arg("--config")
        .arg(&cfg)
        .args(["run", "--source", "pattern", "--timer-file"])
        .arg(&timer)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let st = Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap();
    assert!(st.success());
    let t = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break Some(s);
        }
        if t.elapsed() > Duration::from_secs(25) {
            child.kill().ok();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let took = t.elapsed();
    let _ = std::fs::remove_file(&cfg);
    assert!(status.is_some(), "did not exit at all");
    // Interrupted start-up handshake (~0.1 s) + shutdown handshake (1.5 s) + black frames.
    assert!(took < Duration::from_millis(2500), "exit took {took:?} after SIGTERM");
    assert_eq!(status.unwrap().code(), Some(0));
}
