//! Run the daemon's capture path (wlr-screencopy + zones) at a fixed fps without a strip, to
//! measure compositor and own CPU on a screen that changes every frame.
//!
//! Usage: load FPS SECONDS [damage]   Without `damage` every tick forces a fresh copy (plain
//! `copy`): the cost of a fully animated screen (game, video), whatever is on screen now.
//! Prints the number of frames captured; measure CPU from outside (/proc/PID/stat).

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("load: wlr-screencopy is Linux only");
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use ambilight::capture::{Capture, FrameSource, WlrScreencopy};
    use ambilight::config::{Edge, From, LayoutEntry};
    use std::time::{Duration, Instant};

    let mut args = std::env::args().skip(1);
    let fps: u32 = args.next().and_then(|v| v.parse().ok()).unwrap_or(10).max(1);
    let secs: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(20);
    let damage = args.next().as_deref() == Some("damage");
    let layout = vec![
        LayoutEntry { edge: Edge::Left, count: 4, from: From::Bottom },
        LayoutEntry { edge: Edge::Top, count: 8, from: From::Left },
        LayoutEntry { edge: Edge::Right, count: 4, from: From::Top },
    ];
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut src = WlrScreencopy::connect()?;
    src.set_damage(damage);
    src.set_timeout(interval);
    src.set_edges(&layout.iter().map(|e| e.edge).collect::<Vec<_>>());
    let (t0, mut next, mut frames) = (Instant::now(), Instant::now(), 0u32);
    while t0.elapsed() < Duration::from_secs(secs) {
        if let Capture::Frame { frame } = src.next()? {
            std::hint::black_box(ambilight::zones::segment_colours(&frame, &layout));
            src.recycle(frame);
            frames += 1;
        }
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    println!("{frames} frames in {secs} s via {}", src.buffer_kind().unwrap_or("?"));
    Ok(())
}
