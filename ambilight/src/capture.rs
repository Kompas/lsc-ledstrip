//! Screen capture: frame type and frame sources (wlr-screencopy, image file, test pattern).
//!
//! Shared contract for the other modules:
//! - `zones` consumes `Frame` (always tightly described by width/height/stride, pixels in `format`).
//!   A source may fill only the edge bands `zones` reads (`zones::band_rects`); pixels outside
//!   them are then unspecified.
//! - `main` drives a `FrameSource`.

/// Pixel layout of `Frame::data`. Byte order in memory, per pixel 4 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Bytes B, G, R, X (wl_shm XRGB8888/ARGB8888 on little-endian).
    Bgrx,
    /// Bytes R, G, B, X (wl_shm XBGR8888/ABGR8888 on little-endian; also used for decoded PNGs).
    Rgbx,
}

/// One captured screen frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (>= width * 4).
    pub stride: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl Frame {
    /// RGB of pixel (x, y). Panics when out of bounds.
    pub fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let i = (y * self.stride + x * 4) as usize;
        let p = &self.data[i..i + 4];
        match self.format {
            PixelFormat::Bgrx => [p[2], p[1], p[0]],
            PixelFormat::Rgbx => [p[0], p[1], p[2]],
        }
    }
}

/// Result of asking a source for the next frame.
pub enum Capture {
    /// New pixels (possibly identical to the previous ones: damage is not a colour change).
    Frame { frame: Frame },
    /// No new pixels since the last `Frame` this source returned: reuse what was computed from
    /// it. Only returned after at least one `Frame`.
    Unchanged,
    /// The display is gone (no Wayland session); caller should go dark and retry later.
    NoDisplay,
}

/// Something that yields frames.
pub trait FrameSource {
    fn next(&mut self) -> anyhow::Result<Capture>;

    /// Hand a frame's storage back for reuse once the caller is done with it (optional).
    fn recycle(&mut self, _frame: Frame) {}
}

// ---------------------------------------------------------------------------
// Pure helpers (platform independent, unit tested)
// ---------------------------------------------------------------------------

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use wayland_client::protocol::{wl_output, wl_shm};
use wayland_client::WEnum;

/// The Wayland socket to connect to: `WAYLAND_DISPLAY` (a name in `runtime_dir`, or an absolute
/// path) when it exists, else the `wayland-N` socket with the lowest N in `runtime_dir`
/// (like kids-timer). `None` = nothing found.
pub fn wayland_socket(display: Option<&OsStr>, runtime_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(d) = display.filter(|d| !d.is_empty()) {
        let p = Path::new(d);
        let p = if p.is_absolute() { Some(p.to_path_buf()) } else { runtime_dir.map(|r| r.join(p)) };
        if let Some(p) = p.filter(|p| p.exists()) {
            return Some(p);
        }
    }
    let dir = runtime_dir?;
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n: u32 = name.strip_prefix("wayland-")?.parse().ok()?;
            Some((n, e.path()))
        })
        .min_by_key(|(n, _)| *n)
        .map(|(_, p)| p)
}

/// Warning text for an output that is not in the normal orientation (rotation is not
/// implemented: zones would land on the wrong edges). `None` for `Normal`.
pub fn transform_warning(t: WEnum<wl_output::Transform>) -> Option<String> {
    match t {
        WEnum::Value(wl_output::Transform::Normal) => None,
        WEnum::Value(t) => Some(format!("output transform {t:?}: rotation is not supported, edges will be wrong")),
        WEnum::Unknown(v) => Some(format!("unknown output transform {v}: rotation is not supported, edges may be wrong")),
    }
}

/// Map a wl_shm buffer format to our `PixelFormat`. `None` = unsupported.
pub fn pixel_format_for(format: wl_shm::Format) -> Option<PixelFormat> {
    match format {
        wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 => Some(PixelFormat::Bgrx),
        wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888 => Some(PixelFormat::Rgbx),
        _ => None,
    }
}

/// Map a DRM fourcc (linux-dmabuf) to our `PixelFormat`. `None` = unsupported.
pub fn pixel_format_for_drm(fourcc: u32) -> Option<PixelFormat> {
    match &fourcc.to_le_bytes() {
        b"XR24" | b"AR24" => Some(PixelFormat::Bgrx),
        b"XB24" | b"AB24" => Some(PixelFormat::Rgbx),
        _ => None,
    }
}

/// Pixel rectangle `[x0, x1) x [y0, y1)`, of which only rows `y % y_step == 0` matter
/// (`y_step` 0 or 1 = every row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x0: u32,
    pub x1: u32,
    pub y0: u32,
    pub y1: u32,
    pub y_step: u32,
}

/// Build a `Frame` from a raw capture buffer, flipping rows when the compositor flagged
/// `y_invert`. With `rects` empty every pixel is copied; otherwise only the pixels inside
/// `rects` (frame coordinates, clamped to the frame, rows per `Rect::y_step`) and the rest of
/// the frame is left as it was in `out` (zero-filled when `out` had the wrong size). `out` is
/// reused as pixel storage.
#[allow(clippy::too_many_arguments)]
pub fn frame_from_buffer(
    src: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
    y_invert: bool,
    rects: &[Rect],
    mut out: Vec<u8>,
) -> Frame {
    let len = stride as usize * height as usize;
    assert!(src.len() >= len, "capture buffer smaller than stride * height");
    let stride_u = stride as usize;
    let src_row = |y: u32| if y_invert { (height - 1 - y) as usize } else { y as usize } * stride_u;
    if rects.is_empty() {
        out.clear();
        if y_invert {
            out.reserve(len);
            for y in 0..height {
                out.extend_from_slice(&src[src_row(y)..src_row(y) + stride_u]);
            }
        } else {
            out.extend_from_slice(&src[..len]);
        }
    } else {
        if out.len() != len {
            out.clear();
            out.resize(len, 0);
        }
        for r in rects {
            let (x0, x1) = (r.x0.min(width) as usize * 4, r.x1.min(width) as usize * 4);
            if x0 >= x1 {
                continue;
            }
            let step = r.y_step.max(1);
            for y in (r.y0.min(height).next_multiple_of(step)..r.y1.min(height)).step_by(step as usize) {
                let (s, d) = (src_row(y), y as usize * stride_u);
                out[d + x0..d + x1].copy_from_slice(&src[s + x0..s + x1]);
            }
        }
    }
    Frame { width, height, stride, format, data: out }
}

// ---------------------------------------------------------------------------
// wlr-screencopy source (Linux only: memfd)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub use wlr::WlrScreencopy;

#[cfg(target_os = "linux")]
mod wlr {
    use super::{
        frame_from_buffer, pixel_format_for, pixel_format_for_drm, transform_warning, wayland_socket, Capture, Frame,
        FrameSource, PixelFormat,
    };
    use crate::config::Edge;
    use crate::ratelimit::RetryGate;
    use anyhow::{anyhow, bail, Context};
    use rustix::event::{poll, PollFd, PollFlags};
    use rustix::fd::{AsFd, FromRawFd, OwnedFd};
    use rustix::fs::{ftruncate, memfd_create, MemfdFlags};
    use rustix::io::Errno;
    use rustix::ioctl::{ioctl, opcode, Opcode, Setter, Updater};
    use rustix::mm::{mmap, munmap, MapFlags, ProtFlags};
    use std::time::{Duration, Instant};
    use wayland_client::backend::WaylandError;
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
    use wayland_protocols::wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1 as params_v1, zwp_linux_dmabuf_v1 as dmabuf_v1,
    };
    use wayland_protocols_wlr::screencopy::v1::client::{
        zwlr_screencopy_frame_v1 as frame_v1, zwlr_screencopy_manager_v1 as manager_v1,
    };

    /// Frame source using the wlroots screencopy protocol (labwc, sway, ...).
    ///
    /// - Uses `copy_with_damage` by default: on a static screen the compositor sends nothing,
    ///   and after `timeout` `Capture::Unchanged` is returned (no copy).
    /// - Prefers a dma-buf (from a /dev/dma_heap heap, see `DMA_HEAPS`) as copy target: the
    ///   compositor then copies with the GPU instead of reading the output back with the CPU
    ///   (on a Pi 400 with labwc that read-back costs the compositor ~17 ms CPU per 1080p
    ///   frame, and capture_output_region does not help: any region not anchored at (0,0)
    ///   costs as much as the whole output). Falls back to wl_shm when there is no heap, the
    ///   compositor offers no dma-buf, or a dma-buf session fails before its first frame (then
    ///   for the life of this source).
    /// - With `set_edges`, only the edge bands `zones` reads are copied out of the buffer.
    /// - Two buffers alternate, so the last completed frame stays intact while the next copy is
    ///   pending; one (band-limited) memcpy per new frame, into storage handed back via `recycle`.
    /// - A pending copy survives a timeout: the next call keeps waiting for it instead of
    ///   starting a new one.
    /// - Lost compositor / failed capture (e.g. output off) -> `Capture::NoDisplay`; a new
    ///   session is opened at most every `REOPEN_EVERY`.
    pub struct WlrScreencopy {
        session: Option<Session>,
        timeout: Duration,
        damage: bool,
        /// Storage reused for returned frames (filled by `recycle`).
        spare: Vec<u8>,
        reopen: RetryGate,
        /// Edges whose bands are copied out of the capture buffer (empty = whole frame).
        edges: Vec<Edge>,
        /// Use a dma-buf copy target when possible.
        dmabuf: bool,
    }

    /// Minimum time between two `Session::open` attempts.
    pub const REOPEN_EVERY: Duration = Duration::from_secs(2);
    /// dma-buf heaps to allocate copy targets from, in order of preference. Both give cached,
    /// CPU-readable pages. CMA comes first: on a Pi 400 the CPU sync of a 1080p system-heap
    /// buffer cost 7-11 ms CPU per frame against 0.6 ms from CMA (presumably swiotlb bouncing:
    /// the GPU cannot address all of system memory).
    const DMA_HEAPS: [&str; 2] = ["/dev/dma_heap/linux,cma", "/dev/dma_heap/system"];
    /// Row alignment of dma-buf copy targets (GPU render targets want aligned rows).
    const DMABUF_STRIDE_ALIGN: u32 = 256;

    impl WlrScreencopy {
        /// Connect using WAYLAND_DISPLAY / XDG_RUNTIME_DIR. Fails when there is no compositor
        /// or it does not offer wlr-screencopy (v2+), wl_shm and a wl_output.
        pub fn connect() -> anyhow::Result<Self> {
            let mut reopen = RetryGate::new(REOPEN_EVERY);
            reopen.try_now(Instant::now());
            let session = Session::open(true)?;
            Ok(Self {
                session: Some(session),
                timeout: Duration::from_secs(1),
                damage: true,
                spare: Vec::new(),
                reopen,
                edges: Vec::new(),
                dmabuf: true,
            })
        }

        /// How long `next()` waits for a new frame before returning the last one unchanged.
        pub fn set_timeout(&mut self, timeout: Duration) {
            self.timeout = timeout;
        }

        /// `true` (default): `copy_with_damage` (blocks until the screen changes).
        /// `false`: plain `copy` (a fresh frame every output refresh). Takes effect on the
        /// next capture request.
        pub fn set_damage(&mut self, damage: bool) {
            self.damage = damage;
        }

        /// Only copy the bands of these edges (as read by `zones::segment_colours`) into
        /// returned frames; the rest of the frame is unspecified. Empty (default) = all pixels.
        pub fn set_edges(&mut self, edges: &[Edge]) {
            self.edges = edges.to_vec();
        }

        /// `true` (default): prefer a dma-buf copy target; `false`: always wl_shm. Takes effect
        /// on the next capture request.
        pub fn set_dmabuf(&mut self, dmabuf: bool) {
            self.dmabuf = dmabuf;
            if let Some(s) = self.session.as_mut() {
                s.allow_dmabuf = dmabuf;
            }
        }

        /// Kind of buffer the last frame was copied into: "dmabuf", "shm" or `None`.
        pub fn buffer_kind(&self) -> Option<&'static str> {
            let s = self.session.as_ref()?;
            let b = s.bufs[s.last?].as_ref()?;
            Some(if b.dmabuf { "dmabuf" } else { "shm" })
        }

        /// Size of the captured output as last announced by the compositor (0x0 before the
        /// first frame).
        pub fn output_size(&self) -> Option<(u32, u32)> {
            self.session.as_ref().map(|s| s.output_size)
        }

        fn frame_from_slot(&mut self, idx: usize) -> Frame {
            let s = self.session.as_ref().expect("session");
            let b = s.bufs[idx].as_ref().expect("buffer");
            let rects = if self.edges.is_empty() {
                Vec::new()
            } else {
                crate::zones::band_rects(b.width, b.height, &self.edges)
            };
            if b.dmabuf {
                // Waits for the GPU copy (implicit fence) and makes the CPU cache coherent.
                dmabuf_sync(&b.fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
            }
            let f = frame_from_buffer(
                b.bytes(),
                b.width,
                b.height,
                b.stride,
                b.pixel,
                b.y_invert,
                &rects,
                std::mem::take(&mut self.spare),
            );
            if b.dmabuf {
                dmabuf_sync(&b.fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
            }
            f
        }

        /// The session is being dropped: when its dma-buf path never produced a frame, stop
        /// using dma-bufs for good (unsupported by this compositor/GPU).
        fn drop_session(&mut self) {
            if let Some(s) = self.session.take() {
                if s.dmabuf_tried && !s.dmabuf_worked && self.dmabuf {
                    log::warn!("wlr-screencopy: dma-buf copy failed; falling back to wl_shm (CPU read-back)");
                    self.dmabuf = false;
                }
            }
        }
    }

    impl FrameSource for WlrScreencopy {
        fn next(&mut self) -> anyhow::Result<Capture> {
            if self.session.is_none() {
                if !self.reopen.try_now(Instant::now()) {
                    return Ok(Capture::NoDisplay);
                }
                match Session::open(self.dmabuf) {
                    Ok(s) => self.session = Some(s),
                    Err(e) => {
                        log::debug!("wlr-screencopy: no display: {e:#}");
                        return Ok(Capture::NoDisplay);
                    }
                }
            }
            let s = self.session.as_mut().expect("session");
            match s.capture(self.timeout, self.damage) {
                Ok(Outcome::Ready(idx)) => Ok(Capture::Frame { frame: self.frame_from_slot(idx) }),
                Ok(Outcome::Timeout) => match s.last {
                    Some(_) => Ok(Capture::Unchanged),
                    None => Ok(Capture::NoDisplay),
                },
                Ok(Outcome::Failed) => {
                    log::debug!("wlr-screencopy: compositor reported failed copy; reconnecting later");
                    self.drop_session();
                    Ok(Capture::NoDisplay)
                }
                Err(Lost::Fatal(e)) => {
                    // Not recoverable by reconnecting (e.g. unsupported pixel format).
                    s.abandon_pending();
                    Err(e)
                }
                Err(Lost::Gone(e)) => {
                    log::debug!("wlr-screencopy: connection lost: {e:#}");
                    self.drop_session();
                    Ok(Capture::NoDisplay)
                }
            }
        }

        fn recycle(&mut self, frame: Frame) {
            if frame.data.capacity() > self.spare.capacity() {
                self.spare = frame.data;
            }
        }
    }

    enum Outcome {
        Ready(usize),
        Timeout,
        Failed,
    }

    enum Lost {
        /// Connection/protocol trouble: drop the session, report NoDisplay.
        Gone(anyhow::Error),
        /// A real error the caller should see.
        Fatal(anyhow::Error),
    }

    impl From<WaylandError> for Lost {
        fn from(e: WaylandError) -> Self {
            Lost::Gone(anyhow!(e))
        }
    }

    struct Output {
        proxy: wl_output::WlOutput,
        width: i32,
        height: i32,
        transform: WEnum<wl_output::Transform>,
    }

    #[derive(Default)]
    struct FrameState {
        /// First supported shm buffer offer: (format, width, height, stride). Unsupported
        /// offers are kept in `rejected` for the error message.
        shm: Option<(wl_shm::Format, u32, u32, u32)>,
        /// dma-buf offer (v3+): (DRM fourcc, width, height).
        dmabuf: Option<(u32, u32, u32)>,
        rejected: Vec<String>,
        buffer_done: bool,
        copy_issued: bool,
        y_invert: bool,
        ready: bool,
        failed: bool,
    }

    struct State {
        outputs: Vec<Output>,
        frame: FrameState,
        /// Manager version < 3 sends no buffer_done; the buffer event is the last one.
        legacy: bool,
    }

    /// What a buffer was allocated for; equal keys can be reused.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BufKey {
        Shm(wl_shm::Format, u32, u32, u32),
        Dma(u32, u32, u32),
    }

    struct Session {
        _conn: Connection,
        queue: EventQueue<State>,
        qh: QueueHandle<State>,
        state: State,
        shm: wl_shm::WlShm,
        manager: manager_v1::ZwlrScreencopyManagerV1,
        output: wl_output::WlOutput,
        output_size: (u32, u32),
        pending: Option<(frame_v1::ZwlrScreencopyFrameV1, usize)>,
        bufs: [Option<Buffer>; 2],
        last: Option<usize>,
        /// linux-dmabuf global and the heap to allocate from (both needed for dma-bufs).
        dmabuf: Option<(dmabuf_v1::ZwpLinuxDmabufV1, OwnedFd)>,
        allow_dmabuf: bool,
        dmabuf_tried: bool,
        dmabuf_worked: bool,
    }

    impl Session {
        fn open(allow_dmabuf: bool) -> anyhow::Result<Self> {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR");
            let display = std::env::var_os("WAYLAND_DISPLAY");
            let conn = match wayland_socket(display.as_deref(), runtime.as_deref().map(std::path::Path::new)) {
                Some(path) => {
                    let stream = std::os::unix::net::UnixStream::connect(&path)
                        .with_context(|| format!("connect to Wayland socket {}", path.display()))?;
                    Connection::from_socket(stream).context("connect to Wayland display")?
                }
                None => Connection::connect_to_env().context("connect to Wayland display")?,
            };
            let (globals, mut queue) = registry_queue_init::<State>(&conn).context("wayland registry")?;
            let qh = queue.handle();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).context("compositor has no wl_shm")?;
            let manager: manager_v1::ZwlrScreencopyManagerV1 = globals
                .bind(&qh, 2..=3, ())
                .context("compositor has no zwlr_screencopy_manager_v1 (v2+); not a wlroots compositor?")?;
            let dmabuf = if allow_dmabuf && manager.version() >= 3 {
                // create_immed needs v2; v3 avoids the feedback machinery of v4+.
                match (open_heap(), globals.bind::<dmabuf_v1::ZwpLinuxDmabufV1, _, _>(&qh, 2..=3, ())) {
                    (Some(heap), Ok(d)) => Some((d, heap)),
                    _ => None,
                }
            } else {
                None
            };
            let mut state = State { outputs: Vec::new(), frame: FrameState::default(), legacy: manager.version() < 3 };
            let outs: Vec<(u32, u32)> = globals.contents().with_list(|l| {
                l.iter().filter(|g| g.interface == "wl_output").map(|g| (g.name, g.version)).collect()
            });
            for (name, version) in outs {
                let idx = state.outputs.len();
                let proxy: wl_output::WlOutput = globals.registry().bind(name, version.min(4), &qh, idx);
                state.outputs.push(Output { proxy, width: 0, height: 0, transform: WEnum::Value(wl_output::Transform::Normal) });
            }
            if state.outputs.is_empty() {
                bail!("compositor has no wl_output");
            }
            queue.roundtrip(&mut state).context("wayland roundtrip")?;
            // Largest current mode wins; ties keep the first announced output.
            let best = state
                .outputs
                .iter()
                .enumerate()
                .max_by_key(|(i, o)| (o.width as i64 * o.height as i64, std::cmp::Reverse(*i)))
                .map(|(i, _)| i)
                .unwrap_or(0);
            let o = &state.outputs[best];
            let output = o.proxy.clone();
            let output_size = (o.width.max(0) as u32, o.height.max(0) as u32);
            if let Some(w) = transform_warning(o.transform) {
                log::warn!("wlr-screencopy: {w}");
            }
            Ok(Self {
                _conn: conn,
                queue,
                qh,
                state,
                shm,
                manager,
                output,
                output_size,
                pending: None,
                bufs: [None, None],
                last: None,
                dmabuf,
                allow_dmabuf,
                dmabuf_tried: false,
                dmabuf_worked: false,
            })
        }

        fn abandon_pending(&mut self) {
            if let Some((f, _)) = self.pending.take() {
                f.destroy();
            }
            let _ = self.queue.flush();
        }

        fn capture(&mut self, timeout: Duration, damage: bool) -> Result<Outcome, Lost> {
            if self.pending.is_none() {
                let frame = self.manager.capture_output(0, &self.output, &self.qh, ());
                let slot = match self.last {
                    Some(i) => 1 - i,
                    None => 0,
                };
                self.state.frame = FrameState::default();
                self.pending = Some((frame, slot));
            }
            let deadline = Instant::now() + timeout;
            loop {
                if !self.pump(deadline)? {
                    return Ok(Outcome::Timeout);
                }
                let fs = &self.state.frame;
                if fs.failed {
                    self.abandon_pending();
                    return Ok(Outcome::Failed);
                }
                if fs.ready {
                    let (frame, slot) = self.pending.take().expect("pending");
                    frame.destroy();
                    let y_invert = fs.y_invert;
                    if let Some(b) = self.bufs[slot].as_mut() {
                        b.y_invert = y_invert;
                        if self.last.is_none() {
                            log::info!(
                                "wlr-screencopy: {}x{} via {}",
                                b.width,
                                b.height,
                                if b.dmabuf { "dma-buf (GPU copy)" } else { "wl_shm (CPU read-back in the compositor)" }
                            );
                        }
                        self.dmabuf_worked |= b.dmabuf;
                    }
                    self.last = Some(slot);
                    return Ok(Outcome::Ready(slot));
                }
                if fs.buffer_done && !fs.copy_issued {
                    self.issue_copy(damage)?;
                }
            }
        }

        /// Pick the buffer to copy into: a dma-buf when allowed and offered, else wl_shm.
        fn wanted_buffer(&self) -> Result<BufKey, Lost> {
            let fs = &self.state.frame;
            if self.allow_dmabuf && self.dmabuf.is_some() {
                if let Some((fourcc, w, h)) = fs.dmabuf.filter(|(f, _, _)| pixel_format_for_drm(*f).is_some()) {
                    return Ok(BufKey::Dma(fourcc, w, h));
                }
            }
            match fs.shm {
                Some((fmt, w, h, stride)) => Ok(BufKey::Shm(fmt, w, h, stride)),
                None => Err(Lost::Fatal(anyhow!(
                    "wlr-screencopy: compositor offered no supported wl_shm format \
                     (need XRGB8888/ARGB8888/XBGR8888/ABGR8888; offered: {})",
                    if fs.rejected.is_empty() { "none".to_string() } else { fs.rejected.join(", ") }
                ))),
            }
        }

        fn issue_copy(&mut self, damage: bool) -> Result<(), Lost> {
            let key = self.wanted_buffer()?;
            let slot = self.pending.as_ref().expect("pending").1;
            let reuse = matches!(&self.bufs[slot], Some(b) if b.key == key);
            if !reuse {
                self.bufs[slot] = None; // destroy old buffer first
                let b = match key {
                    BufKey::Shm(fmt, w, h, stride) => {
                        let pixel = pixel_format_for(fmt).expect("filtered in event handler");
                        Buffer::shm(&self.shm, &self.qh, fmt, pixel, w, h, stride).map_err(Lost::Fatal)?
                    }
                    BufKey::Dma(fourcc, w, h) => {
                        let (mgr, heap) = self.dmabuf.as_ref().expect("checked in wanted_buffer");
                        self.dmabuf_tried = true;
                        // Allocation trouble is a dma-buf failure, not a fatal error: retry on wl_shm.
                        Buffer::dmabuf(mgr, heap, &self.qh, fourcc, w, h).map_err(Lost::Gone)?
                    }
                };
                let (w, h) = (b.width, b.height);
                self.bufs[slot] = Some(b);
                // A different size invalidates the other slot as "last frame".
                if let Some(o) = &self.bufs[1 - slot] {
                    if o.width != w || o.height != h {
                        self.bufs[1 - slot] = None;
                        if self.last == Some(1 - slot) {
                            self.last = None;
                        }
                    }
                }
            }
            let b = self.bufs[slot].as_ref().expect("buffer");
            self.output_size = (b.width, b.height);
            let frame = &self.pending.as_ref().expect("pending").0;
            if damage {
                frame.copy_with_damage(&b.buffer);
            } else {
                frame.copy(&b.buffer);
            }
            self.state.frame.copy_issued = true;
            Ok(())
        }

        /// Dispatch events until the frame state needs attention (`true`) or the deadline
        /// passes (`false`).
        fn pump(&mut self, deadline: Instant) -> Result<bool, Lost> {
            loop {
                self.queue.dispatch_pending(&mut self.state).map_err(|e| Lost::Gone(anyhow!(e)))?;
                let fs = &self.state.frame;
                if fs.failed || fs.ready || (fs.buffer_done && !fs.copy_issued) {
                    return Ok(true);
                }
                self.queue.flush()?;
                let Some(guard) = self.queue.prepare_read() else { continue };
                let now = Instant::now();
                if now >= deadline {
                    return Ok(false);
                }
                let ts = rustix::fs::Timespec::try_from(deadline - now)
                    .map_err(|_| Lost::Fatal(anyhow!("timeout out of range")))?;
                {
                    let fd = guard.connection_fd();
                    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                    match poll(&mut fds, Some(&ts)) {
                        Ok(0) => return Ok(false),
                        Ok(_) => {}
                        Err(Errno::INTR) => continue,
                        Err(e) => return Err(Lost::Gone(anyhow!(e))),
                    }
                }
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }

    // --- dma-buf ioctls (linux/dma-heap.h, linux/dma-buf.h) ---

    fn open_heap() -> Option<OwnedFd> {
        use rustix::fs::{open, Mode, OFlags};
        for path in DMA_HEAPS {
            match open(path, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()) {
                Ok(fd) => return Some(fd),
                Err(e) => log::debug!("wlr-screencopy: dma-buf heap {path}: {e}"),
            }
        }
        log::debug!("wlr-screencopy: no usable dma-buf heap; using wl_shm");
        None
    }

    #[repr(C)]
    struct DmaHeapAllocationData {
        len: u64,
        fd: u32,
        fd_flags: u32,
        heap_flags: u64,
    }
    const DMA_HEAP_IOCTL_ALLOC: Opcode = opcode::read_write::<DmaHeapAllocationData>(b'H', 0);

    #[repr(C)]
    struct DmaBufSync {
        flags: u64,
    }
    const DMA_BUF_IOCTL_SYNC: Opcode = opcode::write::<DmaBufSync>(b'b', 0);
    const DMA_BUF_SYNC_READ: u64 = 1;
    const DMA_BUF_SYNC_START: u64 = 0;
    const DMA_BUF_SYNC_END: u64 = 4;

    fn dmabuf_sync(fd: &OwnedFd, flags: u64) {
        loop {
            // SAFETY: DMA_BUF_IOCTL_SYNC takes a struct dma_buf_sync by pointer.
            match unsafe { ioctl(fd, Setter::<DMA_BUF_IOCTL_SYNC, DmaBufSync>::new(DmaBufSync { flags })) } {
                Err(Errno::INTR) | Err(Errno::AGAIN) => continue,
                Err(e) => {
                    log::debug!("wlr-screencopy: DMA_BUF_IOCTL_SYNC: {e}");
                    return;
                }
                Ok(()) => return,
            }
        }
    }

    /// A wl_buffer backed by CPU-mappable memory: a memfd (wl_shm) or a dma-buf.
    struct Buffer {
        fd: OwnedFd,
        ptr: *mut std::ffi::c_void,
        len: usize,
        pool: Option<wl_shm_pool::WlShmPool>,
        buffer: wl_buffer::WlBuffer,
        key: BufKey,
        dmabuf: bool,
        pixel: PixelFormat,
        width: u32,
        height: u32,
        stride: u32,
        y_invert: bool,
    }

    fn check_geometry(width: u32, height: u32, stride: u32) -> anyhow::Result<usize> {
        if stride < width.saturating_mul(4) || width == 0 || height == 0 {
            bail!("wlr-screencopy: bogus buffer geometry {width}x{height} stride {stride}");
        }
        let len = stride as usize * height as usize;
        i32::try_from(len).context("capture buffer too large")?;
        Ok(len)
    }

    fn map(fd: &OwnedFd, len: usize, prot: ProtFlags) -> anyhow::Result<*mut std::ffi::c_void> {
        // SAFETY: fresh shared mapping of an fd we own, length <= its size.
        unsafe { mmap(std::ptr::null_mut(), len, prot, MapFlags::SHARED, fd, 0) }.context("mmap capture buffer")
    }

    impl Buffer {
        fn shm(
            shm: &wl_shm::WlShm,
            qh: &QueueHandle<State>,
            fmt: wl_shm::Format,
            pixel: PixelFormat,
            width: u32,
            height: u32,
            stride: u32,
        ) -> anyhow::Result<Self> {
            let len = check_geometry(width, height, stride)?;
            let fd = memfd_create("ambilight-screencopy", MemfdFlags::CLOEXEC).context("memfd_create")?;
            ftruncate(&fd, len as u64).context("ftruncate memfd")?;
            let ptr = map(&fd, len, ProtFlags::READ | ProtFlags::WRITE)?;
            let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
            let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, fmt, qh, ());
            let key = BufKey::Shm(fmt, width, height, stride);
            Ok(Self { fd, ptr, len, pool: Some(pool), buffer, key, dmabuf: false, pixel, width, height, stride, y_invert: false })
        }

        fn dmabuf(
            mgr: &dmabuf_v1::ZwpLinuxDmabufV1,
            heap: &OwnedFd,
            qh: &QueueHandle<State>,
            fourcc: u32,
            width: u32,
            height: u32,
        ) -> anyhow::Result<Self> {
            let pixel = pixel_format_for_drm(fourcc).ok_or_else(|| anyhow!("unsupported dma-buf format {fourcc:#x}"))?;
            let stride = (width.saturating_mul(4)).div_ceil(DMABUF_STRIDE_ALIGN) * DMABUF_STRIDE_ALIGN;
            let len = check_geometry(width, height, stride)?;
            let mut req = DmaHeapAllocationData {
                len: len as u64,
                fd: 0,
                fd_flags: (rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC).bits(),
                heap_flags: 0,
            };
            // SAFETY: DMA_HEAP_IOCTL_ALLOC fills `fd` in struct dma_heap_allocation_data.
            unsafe { ioctl(heap, Updater::<DMA_HEAP_IOCTL_ALLOC, DmaHeapAllocationData>::new(&mut req)) }
                .context("dma-heap alloc")?;
            // SAFETY: the kernel just handed us this new fd.
            let fd = unsafe { OwnedFd::from_raw_fd(req.fd as i32) };
            let ptr = map(&fd, len, ProtFlags::READ)?;
            let params = mgr.create_params(qh, ());
            params.add(fd.as_fd(), 0, 0, stride, 0, 0); // modifier 0 = DRM_FORMAT_MOD_LINEAR
            let buffer = params.create_immed(width as i32, height as i32, fourcc, params_v1::Flags::empty(), qh, ());
            params.destroy();
            let key = BufKey::Dma(fourcc, width, height);
            Ok(Self { fd, ptr, len, pool: None, buffer, key, dmabuf: true, pixel, width, height, stride, y_invert: false })
        }

        fn bytes(&self) -> &[u8] {
            // SAFETY: mapping is valid for `len` bytes for the lifetime of self; the compositor
            // only writes into this buffer while a copy into it is pending, and we never read a
            // slot that has a copy pending.
            unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
        }
    }

    impl Drop for Buffer {
        fn drop(&mut self) {
            self.buffer.destroy();
            if let Some(p) = &self.pool {
                p.destroy();
            }
            // SAFETY: ptr/len came from our mmap call.
            unsafe {
                let _ = munmap(self.ptr, self.len);
            }
        }
    }

    // --- event dispatch ---

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_output::WlOutput, usize> for State {
        fn event(state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
            let Some(o) = state.outputs.get_mut(*idx) else { return };
            match event {
                wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, .. }
                    if flags.contains(wl_output::Mode::Current) =>
                {
                    o.width = width;
                    o.height = height;
                }
                wl_output::Event::Geometry { transform, .. } => o.transform = transform,
                _ => {}
            }
        }
    }

    impl Dispatch<wl_shm::WlShm, ()> for State {
        fn event(_: &mut Self, _: &wl_shm::WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_shm_pool::WlShmPool, ()> for State {
        fn event(_: &mut Self, _: &wl_shm_pool::WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<wl_buffer::WlBuffer, ()> for State {
        fn event(_: &mut Self, _: &wl_buffer::WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<dmabuf_v1::ZwpLinuxDmabufV1, ()> for State {
        fn event(_: &mut Self, _: &dmabuf_v1::ZwpLinuxDmabufV1, _: dmabuf_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<params_v1::ZwpLinuxBufferParamsV1, ()> for State {
        fn event(_: &mut Self, _: &params_v1::ZwpLinuxBufferParamsV1, _: params_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}

        // Only create_immed is used, but declare the child of `created` so a stray one is harmless.
        wayland_client::event_created_child!(State, params_v1::ZwpLinuxBufferParamsV1, [
            params_v1::EVT_CREATED_OPCODE => (wl_buffer::WlBuffer, ()),
        ]);
    }

    impl Dispatch<manager_v1::ZwlrScreencopyManagerV1, ()> for State {
        fn event(_: &mut Self, _: &manager_v1::ZwlrScreencopyManagerV1, _: manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<frame_v1::ZwlrScreencopyFrameV1, ()> for State {
        fn event(state: &mut Self, _: &frame_v1::ZwlrScreencopyFrameV1, event: frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            let fs = &mut state.frame;
            match event {
                frame_v1::Event::Buffer { format, width, height, stride } => {
                    match format {
                        WEnum::Value(f) if pixel_format_for(f).is_some() => {
                            if fs.shm.is_none() {
                                fs.shm = Some((f, width, height, stride));
                            }
                        }
                        WEnum::Value(f) => fs.rejected.push(format!("{f:?}")),
                        WEnum::Unknown(v) => fs.rejected.push(format!("0x{v:08x}")),
                    }
                    if state.legacy {
                        fs.buffer_done = true;
                    }
                }
                frame_v1::Event::LinuxDmabuf { format, width, height } => fs.dmabuf = Some((format, width, height)),
                frame_v1::Event::BufferDone => fs.buffer_done = true,
                frame_v1::Event::Flags { flags } => {
                    let bits = match flags {
                        WEnum::Value(f) => f.bits(),
                        WEnum::Unknown(v) => v,
                    };
                    fs.y_invert = bits & frame_v1::Flags::YInvert.bits() != 0;
                }
                frame_v1::Event::Ready { .. } => fs.ready = true,
                frame_v1::Event::Failed => fs.failed = true,
                _ => {} // damage: not needed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_format_mapping() {
        assert_eq!(pixel_format_for(wl_shm::Format::Xrgb8888), Some(PixelFormat::Bgrx));
        assert_eq!(pixel_format_for(wl_shm::Format::Argb8888), Some(PixelFormat::Bgrx));
        assert_eq!(pixel_format_for(wl_shm::Format::Xbgr8888), Some(PixelFormat::Rgbx));
        assert_eq!(pixel_format_for(wl_shm::Format::Abgr8888), Some(PixelFormat::Rgbx));
        assert_eq!(pixel_format_for(wl_shm::Format::Rgb565), None);
        assert_eq!(pixel_format_for(wl_shm::Format::Xrgb2101010), None);
    }

    #[test]
    fn wayland_socket_fallback() {
        // Defect 8: WAYLAND_DISPLAY unset or stale -> first wayland-N socket in XDG_RUNTIME_DIR.
        use std::ffi::OsStr;
        let dir = std::env::temp_dir().join(format!("amb-wl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(wayland_socket(None, Some(&dir)), None, "nothing there");
        for f in ["wayland-1.lock", "wayland-10", "wayland-1", "wayland-x", "pipewire-0"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let w1 = Some(dir.join("wayland-1"));
        assert_eq!(wayland_socket(None, Some(&dir)), w1, "unset -> lowest wayland-N");
        assert_eq!(wayland_socket(Some(OsStr::new("wayland-0")), Some(&dir)), w1, "stale -> fallback");
        assert_eq!(wayland_socket(Some(OsStr::new("wayland-10")), Some(&dir)), Some(dir.join("wayland-10")));
        assert_eq!(wayland_socket(Some(OsStr::new("")), Some(&dir)), w1);
        let abs = dir.join("wayland-10");
        assert_eq!(wayland_socket(Some(abs.as_os_str()), None), Some(abs.clone()), "absolute path kept");
        assert_eq!(wayland_socket(None, None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rotated_output_warns() {
        // Defect 9: rotation is not implemented, so a rotated output must at least be reported.
        use wayland_client::protocol::wl_output::Transform;
        use wayland_client::WEnum;
        assert_eq!(transform_warning(WEnum::Value(Transform::Normal)), None);
        for t in [Transform::_90, Transform::_180, Transform::Flipped270] {
            let w = transform_warning(WEnum::Value(t)).expect("warning");
            assert!(w.contains("rotat"), "{w}");
        }
        assert!(transform_warning(WEnum::Unknown(42)).is_some());
    }

    #[test]
    fn xrgb_bytes_decode_as_rgb() {
        // XRGB8888 pixel 0x00112233 little-endian = bytes 33 22 11 00.
        let f = frame_from_buffer(&[0x33, 0x22, 0x11, 0], 1, 1, 4, PixelFormat::Bgrx, false, &[], Vec::new());
        assert_eq!(f.rgb(0, 0), [0x11, 0x22, 0x33]);
        let f = frame_from_buffer(&[0x11, 0x22, 0x33, 0], 1, 1, 4, PixelFormat::Rgbx, false, &[], Vec::new());
        assert_eq!(f.rgb(0, 0), [0x11, 0x22, 0x33]);
    }

    /// 2x3 image with stride 12 (4 bytes padding per row); row r has red = r.
    fn rows() -> Vec<u8> {
        let mut v = Vec::new();
        for r in 0..3u8 {
            for _ in 0..2 {
                v.extend_from_slice(&[r, 0, 0, 0]);
            }
            v.extend_from_slice(&[0xEE; 4]);
        }
        v
    }

    #[test]
    fn no_invert_keeps_rows() {
        let f = frame_from_buffer(&rows(), 2, 3, 12, PixelFormat::Rgbx, false, &[], Vec::new());
        assert_eq!((f.width, f.height, f.stride, f.data.len()), (2, 3, 12, 36));
        for y in 0..3 {
            assert_eq!(f.rgb(1, y)[0], y as u8);
        }
    }

    #[test]
    fn drm_format_mapping() {
        let cc = |s: &[u8; 4]| u32::from_le_bytes(*s);
        assert_eq!(pixel_format_for_drm(cc(b"XR24")), Some(PixelFormat::Bgrx));
        assert_eq!(pixel_format_for_drm(cc(b"AR24")), Some(PixelFormat::Bgrx));
        assert_eq!(pixel_format_for_drm(cc(b"XB24")), Some(PixelFormat::Rgbx));
        assert_eq!(pixel_format_for_drm(cc(b"AB24")), Some(PixelFormat::Rgbx));
        assert_eq!(pixel_format_for_drm(cc(b"RG16")), None);
    }

    #[test]
    fn rects_copy_only_their_pixels() {
        // 4x3, stride 16; pixel (x, y) has red = 10 * y + x.
        let mut src = Vec::new();
        for y in 0..3u8 {
            for x in 0..4u8 {
                src.extend_from_slice(&[10 * y + x, 0, 0, 0]);
            }
        }
        let rects = [Rect { x0: 0, x1: 1, y0: 0, y1: 3, y_step: 1 }, Rect { x0: 2, x1: 9, y0: 2, y1: 9, y_step: 0 }];
        for inv in [false, true] {
            let f = frame_from_buffer(&src, 4, 3, 16, PixelFormat::Rgbx, inv, &rects, Vec::new());
            assert_eq!(f.data.len(), 48);
            let want = |x: u32, y: u32| {
                let sy = if inv { 2 - y } else { y };
                10 * sy as u8 + x as u8
            };
            for y in 0..3 {
                assert_eq!(f.rgb(0, y)[0], want(0, y), "left band inv={inv}");
                assert_eq!(f.rgb(1, y)[0], 0, "outside the rects stays zero");
            }
            assert_eq!(f.rgb(2, 2)[0], want(2, 2));
            assert_eq!(f.rgb(3, 2)[0], want(3, 2));
            assert_eq!(f.rgb(3, 1)[0], 0);
        }
        // y_step 2: only even rows are copied.
        let f = frame_from_buffer(&src, 4, 3, 16, PixelFormat::Rgbx, false, &[Rect { x0: 0, x1: 4, y0: 0, y1: 3, y_step: 2 }], Vec::new());
        assert_eq!((f.rgb(3, 0)[0], f.rgb(3, 1)[0], f.rgb(3, 2)[0]), (3, 0, 23));
        // Reused storage of the right size keeps its pixels outside the rects.
        let f = frame_from_buffer(&src, 4, 3, 16, PixelFormat::Rgbx, false, &rects, vec![9; 48]);
        assert_eq!(f.rgb(1, 1), [9, 9, 9]);
        assert_eq!(f.rgb(0, 1)[0], 10);
    }

    #[test]
    fn y_invert_flips_rows() {
        let f = frame_from_buffer(&rows(), 2, 3, 12, PixelFormat::Rgbx, true, &[], vec![9; 100]);
        assert_eq!(f.data.len(), 36);
        for y in 0..3 {
            assert_eq!(f.rgb(0, y)[0], 2 - y as u8);
            assert_eq!(f.rgb(1, y)[0], 2 - y as u8);
        }
    }
}
