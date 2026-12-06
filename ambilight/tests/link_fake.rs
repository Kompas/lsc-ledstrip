//! Loopback test against the Python fake strip (golden/fake_strip.py).
//! Python with `cryptography` comes from $AMB_FAKE_PYTHON or the scratchpad venv; skipped when absent.
use ambilight::link::Link;
use ambilight::proto::SegmentMap;
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_PY: &str = "/private/tmp/claude-501/s/754401606201/scratchpad/tvenv/bin/python";
const DEV_ID: &str = "bf9a44fcc06e3677cdgltz"; // fake_strip.py hard-codes this device's crc
const KEY: &[u8; 16] = b"0123456789abcdef";

fn python() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var("AMB_FAKE_PYTHON").unwrap_or_else(|_| DEFAULT_PY.into()));
    p.exists().then_some(p)
}

fn free_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[test]
fn handshake_and_frames_against_fake_strip() {
    let Some(py) = python() else {
        eprintln!("SKIP: fake strip python not found (set AMB_FAKE_PYTHON)");
        return;
    };
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../golden/fake_strip.py");
    let port = free_port();
    let mut child = Command::new(py)
        .arg("-u")
        .arg(&script)
        .arg(port.to_string())
        .arg(std::str::from_utf8(KEY).unwrap())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn fake strip");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert!(line.contains("listening"), "{line}");

    let strip: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut link = Link::connect_to(strip, 0, DEV_ID, *KEY).expect("handshake with fake strip");
    assert!(link.is_healthy());

    let map = SegmentMap::identity(16).unwrap();
    let red = vec![[255u8, 0, 0]; 16];
    let mut grad = vec![[0u8; 3]; 16];
    grad[3] = [0, 0, 255];
    link.send(&red, &map).unwrap();
    link.send(&grad, &map).unwrap();

    // Send policy with synthetic time.
    let t = Instant::now();
    assert!(link.push(&red, &map, t).unwrap(), "first push sends");
    assert!(!link.push(&red, &map, t + Duration::from_millis(100)).unwrap(), "unchanged: no send");
    let near: Vec<[u8; 3]> = vec![[253, 2, 0]; 16];
    assert!(!link.push(&near, &map, t + Duration::from_millis(200)).unwrap(), "change <= 2: no send");
    assert!(link.push(&red, &map, t + Duration::from_millis(1100)).unwrap(), "resend after 1 s");
    assert!(link.push(&grad, &map, t + Duration::from_millis(1150)).unwrap(), "change: send");
    link.blackout(16, 3, Duration::from_millis(1)).unwrap();
    assert_eq!(link.frames_sent(), 2 + 3 + 3);

    std::thread::sleep(Duration::from_millis(300));
    child.kill().ok();
    let status = child.wait().unwrap();
    assert_ne!(status.code(), Some(3), "fake strip saw > 16 segments");
    let lines: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    let ev = |e: &str| lines.iter().filter(|l| l["event"] == e).count();
    assert_eq!(ev("handshake_ok"), 1, "{lines:?}");
    assert_eq!(ev("invalid"), 0, "{lines:?}");
    let colours: Vec<&serde_json::Value> = lines.iter().filter(|l| l["event"] == "colour").collect();
    assert_eq!(colours.len(), 8, "{lines:?}");
    // Every frame: 16 segments, identity map, ctrl crc in the AAD, strictly increasing seq.
    let mut last_seq = 0;
    for c in &colours {
        assert_eq!(c["segments"], 16);
        assert_eq!(c["mapping"], serde_json::json!((1..=16).collect::<Vec<u8>>()));
        assert_eq!(c["crc"], "acc3ba9b");
        let s = c["seq"].as_u64().unwrap();
        assert!(s > last_seq);
        last_seq = s;
    }
    assert_eq!(colours[0]["colours_hsv"][0], serde_json::json!([0, 1000, 1000]));
    assert_eq!(colours[1]["colours_hsv"][3], serde_json::json!([240, 1000, 1000]));
    assert_eq!(colours[1]["colours_hsv"][0], serde_json::json!([0, 0, 0]));
    assert_eq!(colours[7]["colours_hsv"][15], serde_json::json!([0, 0, 0]));
}

#[test]
fn no_reply_fails_after_timeout() {
    // Nobody listens on this port: connect must give up (3 attempts) instead of hanging.
    // Uses a single raw handshake attempt via open_to + maintain to keep the test short.
    let port = free_port();
    let strip: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut link = Link::open_to(strip, 0, DEV_ID, *KEY).unwrap();
    let t = Instant::now();
    assert!(link.maintain(t), "first maintain attempts a handshake");
    assert!(!link.is_healthy());
    assert!(!link.has_key());
    assert!(t.elapsed() <= Duration::from_secs(4));
    // Backoff: no new attempt right away.
    assert!(!link.maintain(Instant::now()));
    let map = SegmentMap::identity(4).unwrap();
    assert!(!link.push(&[[1, 2, 3]; 4], &map, Instant::now()).unwrap(), "no key: nothing sent");
}

/// Defect 2: another sender (or a strip power-dip) revoked our key. The shutdown black must
/// still reach the strip, so shutdown re-handshakes first instead of sending with the dead key.
#[test]
fn shutdown_black_survives_revoked_key() {
    let Some(py) = python() else {
        eprintln!("SKIP: fake strip python not found (set AMB_FAKE_PYTHON)");
        return;
    };
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../golden/fake_strip.py");
    let port = free_port();
    let mut child = Command::new(py)
        .arg("-u")
        .arg(&script)
        .arg(port.to_string())
        .arg(std::str::from_utf8(KEY).unwrap())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn fake strip");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert!(line.contains("listening"), "{line}");

    let strip: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut ours = Link::connect_to(strip, 0, DEV_ID, *KEY).expect("handshake");
    let _other = Link::connect_to(strip, 0, DEV_ID, *KEY).expect("second sender handshake"); // revokes ours
    let t = Instant::now();
    ours.shutdown_blackout(16).unwrap();
    assert!(t.elapsed() < Duration::from_secs(2));

    std::thread::sleep(Duration::from_millis(300));
    child.kill().ok();
    child.wait().unwrap();
    let lines: Vec<serde_json::Value> = out.lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect();
    let ev = |e: &str| lines.iter().filter(|l| l["event"] == e).count();
    assert_eq!(ev("invalid"), 0, "black sent with a revoked key: {lines:?}");
    assert_eq!(ev("handshake_ok"), 3, "{lines:?}");
    let colours: Vec<&serde_json::Value> = lines.iter().filter(|l| l["event"] == "colour").collect();
    assert_eq!(colours.len(), 3, "{lines:?}");
    for c in colours {
        assert!(c["colours_hsv"].as_array().unwrap().iter().all(|v| v[2] == 0), "{c}");
    }
}
