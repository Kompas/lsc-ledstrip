//! Grab frames via wlr-screencopy: write one to PNG, compare the zone colours of the daemon's
//! capture path (dma-buf, edge bands only) with a full wl_shm capture, and time both paths.
//!
//! Usage: grab [OUT.png] [CONFIG.toml]   (default grab.png and the example left/top/right
//! layout; needs WAYLAND_DISPLAY / XDG_RUNTIME_DIR). Exit status 1 when the two paths differ by
//! more than 6 per channel in any segment (keep the screen still while it runs).

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("grab: wlr-screencopy is Linux only");
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use ambilight::capture::{Capture, Frame, FrameSource, WlrScreencopy};
    use ambilight::config::{Config, Edge, From, LayoutEntry};
    use ambilight::zones::segment_colours;
    use std::time::{Duration, Instant};

    /// Max per-channel difference allowed between the two capture paths.
    const TOLERANCE: i32 = 6;

    /// Process CPU time in ms (user + system, all threads) from /proc/self/stat.
    fn cpu_ms() -> f64 {
        let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let f: Vec<&str> = s.rsplit(')').next().unwrap_or("").split_whitespace().collect();
        let t = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        (t(11) + t(12)) * 10.0 // fields 14+15, clock ticks of 10 ms
    }

    /// A fresh frame (plain copy, so it never waits for damage).
    fn grab(src: &mut WlrScreencopy) -> anyhow::Result<Frame> {
        for _ in 0..20 {
            match src.next()? {
                Capture::Frame { frame } => return Ok(frame),
                Capture::Unchanged => continue,
                Capture::NoDisplay => anyhow::bail!("NoDisplay"),
            }
        }
        anyhow::bail!("no fresh frame")
    }

    /// Wall and CPU ms per frame over `n` fresh frames.
    fn time(src: &mut WlrScreencopy, n: u32) -> anyhow::Result<(f64, f64)> {
        let (t0, c0) = (Instant::now(), cpu_ms());
        for _ in 0..n {
            let f = grab(src)?;
            src.recycle(f);
        }
        Ok((t0.elapsed().as_secs_f64() * 1000.0 / n as f64, (cpu_ms() - c0) / n as f64))
    }

    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "grab.png".into());
    let layout = match args.next() {
        Some(p) => Config::load(std::path::Path::new(&p))?.layout,
        None => vec![
            LayoutEntry { edge: Edge::Left, count: 4, from: From::Bottom },
            LayoutEntry { edge: Edge::Top, count: 8, from: From::Left },
            LayoutEntry { edge: Edge::Right, count: 4, from: From::Top },
        ],
    };
    let edges: Vec<Edge> = layout.iter().map(|e| e.edge).collect();

    // Reference: full output into wl_shm, every pixel copied.
    let mut shm = WlrScreencopy::connect()?;
    shm.set_damage(false);
    shm.set_dmabuf(false);
    shm.set_timeout(Duration::from_millis(500));
    // Daemon path: dma-buf when available, only the edge bands copied out.
    let mut band = WlrScreencopy::connect()?;
    band.set_damage(false);
    band.set_edges(&edges);
    band.set_timeout(Duration::from_millis(500));

    let full = grab(&mut shm)?;
    let sparse = grab(&mut band)?;
    let full2 = grab(&mut shm)?;
    println!("frame {}x{} stride {} format {:?}", full.width, full.height, full.stride, full.format);
    let mut img = image::RgbImage::new(full.width, full.height);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgb(full.rgb(x, y));
    }
    img.save(&out)?;
    println!("wrote {out}");

    let a = segment_colours(&full, &layout);
    let b = segment_colours(&sparse, &layout);
    let a2 = segment_colours(&full2, &layout);
    println!("seg  shm-full      {:<14} diff", format!("{}-bands", band.buffer_kind().unwrap_or("?")));
    let mut worst = 0;
    let mut i = 0;
    for e in &layout {
        for k in 0..e.count {
            let d = (0..3).map(|c| (a[i][c] as i32 - b[i][c] as i32).abs()).max().unwrap_or(0);
            worst = worst.max(d);
            println!("{i:2} {:<5}[{k}] {:<13} {:<14} {d}", format!("{:?}", e.edge), format!("{:?}", a[i]), format!("{:?}", b[i]));
            i += 1;
        }
    }
    let drift = (0..a.len())
        .flat_map(|i| (0..3).map(move |c| (i, c)))
        .map(|(i, c)| (a[i][c] as i32 - a2[i][c] as i32).abs())
        .max()
        .unwrap_or(0);
    println!("max diff shm-full vs bands: {worst} (tolerance {TOLERANCE}); screen drift between shm grabs: {drift}");

    let (w, c) = time(&mut shm, 30)?;
    println!("wl_shm full copy:   wall {w:.1} ms/frame, own CPU {c:.2} ms/frame");
    let (w, c) = time(&mut band, 30)?;
    println!("{} bands copy: wall {w:.1} ms/frame, own CPU {c:.2} ms/frame", band.buffer_kind().unwrap_or("?"));

    if worst > TOLERANCE {
        std::process::exit(1);
    }
    Ok(())
}
