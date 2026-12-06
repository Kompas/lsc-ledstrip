//! Poll a WlrScreencopy source for N seconds and print every state change
//! (frame changed / unchanged / NoDisplay). Used to test compositor restarts.
//!
//! Usage: watch [SECONDS]   (default 10)

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("watch: wlr-screencopy is Linux only");
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use ambilight::capture::{Capture, FrameSource, WlrScreencopy};
    use std::time::{Duration, Instant};

    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let mut src = WlrScreencopy::connect()?;
    src.set_timeout(Duration::from_millis(500));
    let t0 = Instant::now();
    let mut last = String::new();
    while t0.elapsed() < Duration::from_secs(secs) {
        let now = match src.next() {
            Ok(Capture::Frame { frame }) => {
                let t = format!("frame {}x{}", frame.width, frame.height);
                src.recycle(frame);
                t
            }
            Ok(Capture::Unchanged) => "unchanged".to_string(),
            Ok(Capture::NoDisplay) => {
                std::thread::sleep(Duration::from_millis(250));
                "NoDisplay".to_string()
            }
            Err(e) => format!("error: {e:#}"),
        };
        if now != last {
            println!("{:6.2}s {now}", t0.elapsed().as_secs_f64());
            last = now;
        }
    }
    Ok(())
}
