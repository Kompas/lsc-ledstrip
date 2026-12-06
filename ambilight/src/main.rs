use ambilight::capture::{Capture, FrameSource};
use ambilight::config::{Config, Edge, MAX_SEGMENTS};
use ambilight::link::Link;
use ambilight::proto::SegmentMap;
use ambilight::ratelimit::LogGate;
use ambilight::source_file::{ImageFile, TestPattern};
use ambilight::{state, zones};
use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Parser)]
#[command(name = "ambilight", version, about = "Ambilight daemon for an LSC Battletron LED strip")]
struct Cli {
    /// Path to the TOML config file.
    #[arg(long, default_value = "/etc/ambilight.toml", global = true)]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct SourceArg {
    /// Frame source: `wlr` (screen, Linux only; default there), `pattern` (red/green/blue full
    /// screens, 2 s each) or `image:<file.png>`.
    #[arg(long)]
    source: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon.
    Run {
        #[command(flatten)]
        source: SourceArg,
        /// Kids-timer file: line 1 = epoch deadline.
        #[arg(long, default_value = "/run/kids-timer/current")]
        timer_file: PathBuf,
    },
    /// Light one white segment at a time (0..n-1, 1 s each), printing its index, then off.
    Calibrate,
    /// Capture one frame and print the colour of every segment.
    DumpZones {
        #[command(flatten)]
        source: SourceArg,
    },
    /// Load and validate the config, then exit.
    CheckConfig,
}

/// Exponential smoothing weight of the previous frame in the colour pipeline.
const SMOOTHING: f32 = 0.5;
/// TestPattern: seconds per colour.
const PATTERN_SECONDS: u32 = 2;
/// Exit status for any config load/validation error (sysexits EX_CONFIG). The systemd unit has
/// RestartPreventExitStatus=78, so a bad config does not restart forever.
const EX_CONFIG: i32 = 78;
/// A repeating error is logged when it changes, otherwise at most this often.
const REPEAT_LOG_EVERY: Duration = Duration::from_secs(60);
/// After a capture error, do not ask the source again for this long.
const CAPTURE_ERROR_PAUSE: Duration = Duration::from_secs(2);

/// Load the config or exit with EX_CONFIG. The error text never contains the raw source.
fn load_config(path: &std::path::Path) -> Config {
    match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ambilight: {e}");
            std::process::exit(EX_CONFIG);
        }
    }
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::CheckConfig => {
            load_config(&cli.config);
            println!("OK");
            Ok(())
        }
        Cmd::DumpZones { source } => dump_zones(&load_config(&cli.config), &source, 15),
        Cmd::Calibrate => calibrate(&load_config(&cli.config)),
        Cmd::Run { source, timer_file } => run(&load_config(&cli.config), &source, &timer_file),
    }
}

/// `edges`: the layout's edges; a screen source only copies their bands out of each capture.
fn open_source(arg: &SourceArg, fps: u32, edges: Vec<Edge>) -> Result<Box<dyn FrameSource>> {
    match arg.source.as_deref() {
        Some("pattern") => Ok(Box::new(TestPattern::new(64, 36, fps * PATTERN_SECONDS))),
        Some(s) if s.starts_with("image:") => Ok(Box::new(ImageFile::open(std::path::Path::new(&s[6..]))?)),
        None | Some("wlr") => wlr_source(fps, edges),
        Some(other) => bail!("unknown --source {other:?} (use wlr, pattern or image:<png>)"),
    }
}

#[cfg(target_os = "linux")]
fn wlr_source(fps: u32, edges: Vec<Edge>) -> Result<Box<dyn FrameSource>> {
    Ok(Box::new(LazyWlr { inner: None, last_try: None, timeout: Duration::from_millis(1000 / fps as u64), edges }))
}

#[cfg(not(target_os = "linux"))]
fn wlr_source(_fps: u32, _edges: Vec<Edge>) -> Result<Box<dyn FrameSource>> {
    bail!("wlr-screencopy is Linux only; use --source pattern or --source image:<png>")
}

/// WlrScreencopy that tolerates a missing compositor at start: reports NoDisplay and retries
/// the connection every 2 s.
#[cfg(target_os = "linux")]
struct LazyWlr {
    inner: Option<ambilight::capture::WlrScreencopy>,
    last_try: Option<Instant>,
    timeout: Duration,
    edges: Vec<Edge>,
}

#[cfg(target_os = "linux")]
impl FrameSource for LazyWlr {
    fn next(&mut self) -> Result<Capture> {
        if self.inner.is_none() {
            if self.last_try.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                std::thread::sleep(self.timeout);
                return Ok(Capture::NoDisplay);
            }
            self.last_try = Some(Instant::now());
            match ambilight::capture::WlrScreencopy::connect() {
                Ok(mut s) => {
                    s.set_timeout(self.timeout);
                    s.set_edges(&self.edges);
                    log::info!("connected to the Wayland compositor");
                    self.inner = Some(s);
                }
                Err(e) => {
                    log::debug!("no Wayland display: {e:#}");
                    return Ok(Capture::NoDisplay);
                }
            }
        }
        self.inner.as_mut().expect("connected").next()
    }

    fn recycle(&mut self, frame: ambilight::capture::Frame) {
        // Without this every frame would allocate (and, for band-only copies, zero) a fresh
        // full-size buffer.
        if let Some(s) = self.inner.as_mut() {
            s.recycle(frame);
        }
    }
}

fn epoch_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn shutdown_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, Arc::clone(&stop)).context("register signal handler")?;
    }
    Ok(stop)
}

fn run(cfg: &Config, source: &SourceArg, timer_file: &std::path::Path) -> Result<()> {
    let stop = shutdown_flag()?;
    let n = cfg.total_segments();
    let map = SegmentMap::identity(n)?;
    let fps = cfg.run.fps;
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut src = open_source(source, fps, cfg.layout.iter().map(|e| e.edge).collect())?;

    let mut link = Link::open(cfg)?;
    link.set_stop_flag(Arc::clone(&stop));
    // One attempt only; further attempts (with backoff) come from `push` inside the loop, which
    // checks the stop flag between them.
    link.maintain(Instant::now());
    if !link.is_healthy() {
        log::error!("strip {} not answering; will keep retrying with backoff", link.strip());
    }

    let mut pipeline = zones::Pipeline::new(cfg.run.brightness_max, SMOOTHING);
    let t0 = Instant::now();
    let mut still = state::StaticTracker::new(Instant::now());
    // Raw segment colours of the last captured frame (reused while the source has nothing new).
    let mut raw: Option<Vec<[u8; 3]>> = None;
    let mut last_mode: Option<state::Mode> = None;
    let mut session_was_up: Option<bool> = None;
    let mut capture_log = LogGate::new(REPEAT_LOG_EVERY);
    let mut capture_pause_until: Option<Instant> = None;
    let mut send_log = LogGate::new(REPEAT_LOG_EVERY);
    let mut next_tick = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        let result = if capture_pause_until.is_some_and(|t| now < t) {
            None
        } else {
            capture_pause_until = None;
            Some(src.next())
        };
        let session_up = match result {
            None => false,
            Some(Ok(Capture::Frame { frame })) => {
                let colours = zones::segment_colours(&frame, &cfg.layout);
                src.recycle(frame);
                still.observe(&colours, Instant::now());
                raw = Some(colours);
                true
            }
            Some(Ok(Capture::Unchanged)) => raw.is_some(),
            Some(Ok(Capture::NoDisplay)) => false,
            Some(Err(e)) => {
                let msg = format!("{e:#}");
                if capture_log.should_log(&msg, now) {
                    log::warn!("capture error: {msg} (pausing capture {CAPTURE_ERROR_PAUSE:?}; repeats logged once per {}s)", REPEAT_LOG_EVERY.as_secs());
                }
                capture_pause_until = Some(now + CAPTURE_ERROR_PAUSE);
                false
            }
        };
        if session_up && capture_log.clear() {
            log::info!("capture recovered");
        }
        if !session_up {
            raw = None;
        }
        if session_was_up != Some(session_up) {
            log::info!("display session {}", if session_up { "up" } else { "down" });
            if session_up {
                still.reset(Instant::now());
            }
            session_was_up = Some(session_up);
        }
        // Smoothing keeps converging on a static screen, so apply every tick.
        let ambi = match &raw {
            Some(r) => pipeline.apply(r),
            None => vec![[0u8; 3]; n],
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let inputs = state::Inputs {
            now: epoch_s(),
            deadline: state::read_deadline(timer_file),
            session_up,
            static_for_s: still.static_for(Instant::now()).as_secs(),
        };
        let mode = state::decide(&inputs, cfg.timer.warn_s as u64, cfg.run.static_off_s as u64);
        let mode_kind = match mode {
            state::Mode::OrangePulse { .. } => state::Mode::OrangePulse { remaining_s: 0 },
            m => m,
        };
        if last_mode != Some(mode_kind) {
            log::info!("mode {mode:?}");
            if mode_kind == state::Mode::Off {
                // Going dark: make sure the black frames are sent with a live key.
                link.request_handshake(Instant::now());
            }
            last_mode = Some(mode_kind);
        }
        let colours = state::overlay(&mode, &ambi, n, t0.elapsed().as_millis() as u64, cfg.timer.pulse_mode);
        let now = Instant::now();
        match link.push(&colours, &map, now) {
            Ok(_) => {
                if send_log.clear() {
                    log::info!("sending to {} works again", link.strip());
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if send_log.should_log(&msg, now) {
                    log::warn!("send failed: {msg} (repeats logged once per {}s)", REPEAT_LOG_EVERY.as_secs());
                }
            }
        }

        next_tick += interval;
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        } else {
            next_tick = now;
        }
    }

    log::info!("shutting down: strip to black");
    if let Err(e) = link.shutdown_blackout(n) {
        log::warn!("final black frame failed: {e:#}");
    }
    Ok(())
}

fn calibrate(cfg: &Config) -> Result<()> {
    let stop = shutdown_flag()?;
    let n = cfg.total_segments().min(MAX_SEGMENTS);
    let map = SegmentMap::identity(n)?;
    let mut link = Link::connect(cfg)?;
    println!("calibrate: {n} segments, 1 s each");
    'outer: for i in 0..n {
        let mut colours = vec![[0u8; 3]; n];
        colours[i] = [255, 255, 255];
        println!("segment {i}");
        // Send 3x within the second: UDP loss is invisible.
        for _ in 0..3 {
            if stop.load(Ordering::Relaxed) {
                break 'outer;
            }
            link.send(&colours, &map)?;
            std::thread::sleep(Duration::from_millis(333));
        }
    }
    link.blackout(n, 3, Duration::from_millis(50))?;
    println!("off");
    Ok(())
}

fn dump_zones(cfg: &Config, source: &SourceArg, fps: u32) -> Result<()> {
    let mut src = open_source(source, fps, cfg.layout.iter().map(|e| e.edge).collect())?;
    // A wlr source may need a few tries to connect and deliver the first frame.
    let started = Instant::now();
    let frame = loop {
        match src.next()? {
            Capture::Frame { frame } => break frame,
            Capture::Unchanged | Capture::NoDisplay if started.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(200))
            }
            Capture::Unchanged | Capture::NoDisplay => bail!("no display"),
        }
    };
    println!("frame {}x{}", frame.width, frame.height);
    let colours = zones::segment_colours(&frame, &cfg.layout);
    let mut i = 0;
    for e in &cfg.layout {
        for k in 0..e.count {
            let [r, g, b] = colours[i];
            println!("{i:2} {:?}[{k}] #{r:02x}{g:02x}{b:02x} ({r},{g},{b})", e.edge);
            i += 1;
        }
    }
    Ok(())
}
