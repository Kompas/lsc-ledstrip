//! Network link to the strip: UDP socket, Razer handshake, session key, colour frames and the
//! send / re-handshake policy.
//!
//! Strip behaviour this is built on (RESEARCH.md, "Strip behaviour probe (T3)"):
//! - colour frames are never acknowledged, the strip holds the last frame forever;
//! - the session key survives idle for >= 10 min, but EVERY new handshake silently revokes the
//!   previous key (so only one process may ever talk to a strip);
//! - the handshake reply only arrives on unicast;
//! - >= 24 segments are ignored and >= 32 hang the strip: frames are only ever built from a
//!   `proto::SegmentMap` (<= 16 segments).
use crate::config::Config;
use crate::proto::{self, Handshake, SegmentMap};
use anyhow::{anyhow, bail, Context, Result};
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long to wait for a type-6 handshake reply.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
/// Handshake timeout on shutdown: together with the black frames it must fit systemd's
/// TimeoutStopSec=5.
pub const SHUTDOWN_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(1500);
/// Handshake attempts in `connect`.
pub const CONNECT_ATTEMPTS: u32 = 3;
/// Never handshake more often than this (a new handshake revokes the previous key).
pub const MIN_HANDSHAKE_GAP: Duration = Duration::from_secs(5);
/// Periodic re-handshake while healthy: proves the strip is alive (the UDP path is silent) and
/// repairs a key that was revoked by a strip power-dip, another sender or a lost reply.
pub const REHANDSHAKE_EVERY: Duration = Duration::from_secs(120);
/// Backoff after failed handshakes: 5, 10, 20, 40 s, then (from `SLOW_AFTER` failures on)
/// one attempt per `BACKOFF_SLOW`.
pub const BACKOFF_START: Duration = Duration::from_secs(5);
pub const SLOW_AFTER: u32 = 5;
pub const BACKOFF_SLOW: Duration = Duration::from_secs(120);
/// Resend the current frame this often, because UDP loss is invisible. Also the only send
/// rate while the link is unhealthy, and the pause after a send error.
pub const RESEND_EVERY: Duration = Duration::from_secs(1);
/// A colour counts as changed when any channel differs by more than this.
pub const CHANGE_THRESHOLD: u8 = 2;

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random source");
    b
}

/// Backoff after `failures` consecutive failed handshakes (failures >= 1).
pub fn backoff(failures: u32) -> Duration {
    if failures >= SLOW_AFTER {
        return BACKOFF_SLOW;
    }
    BACKOFF_START * (1u32 << failures.saturating_sub(1))
}

/// True when any channel of any segment differs by more than `CHANGE_THRESHOLD`, or the length differs.
pub fn colours_changed(a: &[[u8; 3]], b: &[[u8; 3]]) -> bool {
    a.len() != b.len()
        || a.iter().zip(b).any(|(x, y)| (0..3).any(|k| x[k].abs_diff(y[k]) > CHANGE_THRESHOLD))
}

pub struct Link {
    sock: UdpSocket,
    strip: SocketAddr,
    local_key: [u8; 16],
    ctrl_crc: [u8; 4],
    dev_crc: [u8; 4],
    key: Option<[u8; 16]>,
    seq: u32,
    /// Healthy = last handshake succeeded.
    healthy: bool,
    failures: u32,
    last_hs_attempt: Option<Instant>,
    next_hs: Instant,
    last_sent: Option<(Vec<[u8; 3]>, SegmentMap)>,
    last_send_at: Option<Instant>,
    /// No sends before this instant (set after a send error).
    send_pause_until: Option<Instant>,
    frames_sent: u64,
    /// When set, a running (non-shutdown) handshake gives up within ~100 ms.
    stop: Option<Arc<AtomicBool>>,
}

impl Link {
    /// Socket bound to 0.0.0.0:40001, strip at `cfg.strip.ip`:40001, then handshake
    /// (up to `CONNECT_ATTEMPTS` tries, >= `MIN_HANDSHAKE_GAP` apart).
    pub fn connect(cfg: &Config) -> Result<Link> {
        let mut link = Link::open(cfg)?;
        link.connect_handshake()?;
        Ok(link)
    }

    /// Socket and parameters from the config, no handshake yet.
    pub fn open(cfg: &Config) -> Result<Link> {
        let ip: IpAddr = cfg.strip.ip.parse().with_context(|| format!("strip.ip {:?}", cfg.strip.ip))?;
        let key: [u8; 16] = cfg
            .strip
            .local_key
            .as_bytes()
            .try_into()
            .map_err(|_| anyhow!("strip.local_key must be 16 bytes"))?;
        Link::open_to(SocketAddr::new(ip, proto::PORT), proto::PORT, &cfg.strip.dev_id, key)
    }

    /// Injectable variant for tests: strip address, local bind port (0 = ephemeral).
    pub fn open_to(strip: SocketAddr, bind_port: u16, dev_id: &str, local_key: [u8; 16]) -> Result<Link> {
        let bind: SocketAddr = if strip.ip().is_loopback() {
            ([127, 0, 0, 1], bind_port).into()
        } else {
            ([0, 0, 0, 0], bind_port).into()
        };
        let sock = UdpSocket::bind(bind).with_context(|| format!("bind UDP {bind}"))?;
        let ctrl_crc = proto::ctrl_crc(proto::CTRL_UUID);
        let now = Instant::now();
        Ok(Link {
            sock,
            strip,
            local_key,
            ctrl_crc,
            dev_crc: proto::dev_crc(dev_id, ctrl_crc),
            key: None,
            seq: 0,
            healthy: false,
            failures: 0,
            last_hs_attempt: None,
            next_hs: now,
            last_sent: None,
            last_send_at: None,
            send_pause_until: None,
            frames_sent: 0,
            stop: None,
        })
    }

    /// `open_to` + `connect_handshake`.
    pub fn connect_to(strip: SocketAddr, bind_port: u16, dev_id: &str, local_key: [u8; 16]) -> Result<Link> {
        let mut link = Link::open_to(strip, bind_port, dev_id, local_key)?;
        link.connect_handshake()?;
        Ok(link)
    }

    /// Up to `CONNECT_ATTEMPTS` handshakes, spaced by at least `MIN_HANDSHAKE_GAP`.
    pub fn connect_handshake(&mut self) -> Result<()> {
        let mut last_err = None;
        for attempt in 1..=CONNECT_ATTEMPTS {
            if let Some(t) = self.last_hs_attempt {
                let wait = MIN_HANDSHAKE_GAP.saturating_sub(t.elapsed());
                std::thread::sleep(wait);
            }
            match self.handshake_once(Instant::now()) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    log::warn!("handshake attempt {attempt}/{CONNECT_ATTEMPTS} with {} failed: {e:#}", self.strip);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("no handshake attempt")))
    }

    /// Abort running handshakes when `stop` becomes true (SIGTERM must not wait for a 3 s
    /// handshake timeout). The shutdown handshake itself is not affected.
    pub fn set_stop_flag(&mut self, stop: Arc<AtomicBool>) {
        self.stop = Some(stop);
    }

    pub fn strip(&self) -> SocketAddr {
        self.strip
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    pub fn is_healthy(&self) -> bool {
        self.healthy
    }

    pub fn frames_sent(&self) -> u64 {
        self.frames_sent
    }

    fn next_seq(&mut self) -> u32 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// One handshake: send type 5, wait <= HANDSHAKE_TIMEOUT for a valid type 6 from the strip IP.
    /// Updates health, backoff and the next re-handshake time.
    fn handshake_once(&mut self, now: Instant) -> Result<()> {
        self.handshake_once_timeout(now, HANDSHAKE_TIMEOUT, true)
    }

    fn handshake_once_timeout(&mut self, now: Instant, timeout: Duration, interruptible: bool) -> Result<()> {
        self.last_hs_attempt = Some(now);
        let res = self.do_handshake(timeout, interruptible);
        match &res {
            Ok(key) => {
                self.key = Some(*key);
                self.failures = 0;
                self.next_hs = Instant::now() + REHANDSHAKE_EVERY;
                // The strip holds whatever it shows; force a resend so the new key is used at once.
                self.last_send_at = None;
                if !self.healthy {
                    log::info!("link up: session with {}", self.strip);
                }
                self.healthy = true;
            }
            Err(_) => {
                self.failures += 1;
                let wait = backoff(self.failures);
                self.next_hs = Instant::now() + wait;
                if self.healthy || self.failures == 1 {
                    log::warn!("link down: no handshake reply from {} (retrying, backoff {}s)", self.strip, wait.as_secs());
                }
                self.healthy = false;
            }
        }
        res.map(|_| ())
    }

    fn do_handshake(&mut self, timeout: Duration, interruptible: bool) -> Result<[u8; 16]> {
        self.drain();
        let hs = Handshake::new(&self.local_key, random(), random());
        let seq = self.next_seq();
        let req = hs.request(seq, &random(), self.ctrl_crc, self.dev_crc);
        self.sock.send_to(&req, self.strip).context("send handshake")?;
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 2048];
        let mut last_err: Option<anyhow::Error> = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(last_err.unwrap_or_else(|| anyhow!("timeout after {timeout:?}")));
            }
            let stop = self.stop.as_ref().filter(|_| interruptible);
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                bail!("interrupted by shutdown");
            }
            let slice = if stop.is_some() { left.min(Duration::from_millis(100)) } else { left };
            self.sock.set_read_timeout(Some(slice))?;
            let (n, from) = match self.sock.recv_from(&mut buf) {
                Ok(r) => r,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
                // ICMP port unreachable surfaces as ConnectionRefused/Reset on some OSes: keep waiting.
                Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset) => {
                    last_err = Some(anyhow!("{e}"));
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(e) => return Err(e).context("recv handshake reply"),
            };
            if from.ip() != self.strip.ip() {
                continue;
            }
            let pkt = &buf[..n];
            match proto::parse_header(pkt) {
                Some((t, _)) if t == proto::TYPE_HANDSHAKE_REPLY => {}
                _ => continue,
            }
            match hs.finish(pkt, self.dev_crc) {
                Ok(key) => return Ok(key),
                Err(e) => last_err = Some(anyhow!("bad handshake reply: {e}")),
            }
        }
    }

    /// Discard anything queued on the socket (stale replies).
    fn drain(&self) {
        let mut buf = [0u8; 2048];
        if self.sock.set_nonblocking(true).is_ok() {
            while self.sock.recv_from(&mut buf).is_ok() {}
            let _ = self.sock.set_nonblocking(false);
        }
    }

    /// True when `maintain(now)` would attempt a handshake: the periodic / backoff time has come
    /// and the last attempt is at least `MIN_HANDSHAKE_GAP` ago.
    pub fn handshake_due(&self, now: Instant) -> bool {
        if now < self.next_hs {
            return false;
        }
        self.last_hs_attempt.is_none_or(|t| now.saturating_duration_since(t) >= MIN_HANDSHAKE_GAP)
    }

    /// Ask for a fresh key soon (e.g. before going dark, so the black frames really land).
    /// Still bound by `MIN_HANDSHAKE_GAP`; no effect while unhealthy (the failure backoff rules).
    pub fn request_handshake(&mut self, now: Instant) {
        if self.healthy && self.next_hs > now {
            self.next_hs = now;
        }
    }

    /// Re-handshake policy; call regularly. Does at most one (blocking, <= 3 s) handshake.
    /// Returns true when a handshake was attempted.
    pub fn maintain(&mut self, now: Instant) -> bool {
        if !self.handshake_due(now) {
            return false;
        }
        let was_healthy = self.healthy;
        let ok = self.handshake_once(now).is_ok();
        if ok && was_healthy {
            log::debug!("periodic re-handshake ok");
        }
        true
    }

    /// Send one colour frame (type 0x10) with the current session key. No policy.
    /// Errors when there is no session key yet.
    pub fn send(&mut self, colours: &[[u8; 3]], map: &SegmentMap) -> Result<()> {
        let Some(key) = self.key else { bail!("no session key") };
        let payload = proto::colour_payload(colours, map)?;
        let seq = self.next_seq();
        let frame = proto::build_frame(proto::TYPE_COLOUR, &payload, &key, seq, &random(), self.ctrl_crc, self.dev_crc);
        self.sock.send_to(&frame, self.strip).context("send colour frame")?;
        self.frames_sent += 1;
        Ok(())
    }

    /// Send policy: send when the colours changed (> CHANGE_THRESHOLD on any channel) or the map
    /// changed, otherwise resend the current frame every RESEND_EVERY. While unhealthy (the key
    /// is probably dead) only the RESEND_EVERY resend. After a send error, nothing for
    /// RESEND_EVERY. Also runs `maintain`. Returns true when a frame was sent.
    pub fn push(&mut self, colours: &[[u8; 3]], map: &SegmentMap, now: Instant) -> Result<bool> {
        self.maintain(now);
        if self.key.is_none() {
            return Ok(false);
        }
        if self.send_pause_until.is_some_and(|t| now < t) {
            return Ok(false);
        }
        let due = match (&self.last_sent, self.last_send_at) {
            (Some((c, m)), Some(t)) => {
                let resend = now.saturating_duration_since(t) >= RESEND_EVERY;
                resend || (self.healthy && (colours_changed(c, colours) || m != map))
            }
            _ => true,
        };
        if !due {
            return Ok(false);
        }
        let res = self.send(colours, map);
        self.last_sent = Some((colours.to_vec(), map.clone()));
        self.last_send_at = Some(now);
        match res {
            Ok(()) => {
                self.send_pause_until = None;
                Ok(true)
            }
            Err(e) => {
                self.send_pause_until = Some(now + RESEND_EVERY);
                Err(e)
            }
        }
    }

    /// Shutdown: one fresh handshake (<= SHUTDOWN_HANDSHAKE_TIMEOUT; the old key may have been
    /// revoked by a power-dip, another sender or a lost periodic reply), then black 3x. When the
    /// handshake fails, black is still sent with the old key, if any.
    pub fn shutdown_blackout(&mut self, n: usize) -> Result<()> {
        if let Err(e) = self.handshake_once_timeout(Instant::now(), SHUTDOWN_HANDSHAKE_TIMEOUT, false) {
            log::warn!("shutdown handshake failed ({e:#}); sending black with the old key");
        }
        if self.key.is_none() {
            bail!("no session key: strip never answered");
        }
        self.blackout(n, 3, Duration::from_millis(50))
    }

    /// All segments black, `times` times, `gap` apart. Used on shutdown.
    pub fn blackout(&mut self, n: usize, times: u32, gap: Duration) -> Result<()> {
        let map = SegmentMap::identity(n.clamp(1, crate::config::MAX_SEGMENTS))?;
        let black = vec![[0u8; 3]; map.len()];
        for i in 0..times {
            if i > 0 {
                std::thread::sleep(gap);
            }
            self.send(&black, &map)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_sequence() {
        let s: Vec<u64> = (1..=7).map(|f| backoff(f).as_secs()).collect();
        // Defect 7: after 5 consecutive failures, one attempt per 2 min (an unpowered strip cannot be hurt by it).
        assert_eq!(s, vec![5, 10, 20, 40, 120, 120, 120]);
        assert_eq!(backoff(1000).as_secs(), 120);
    }

    #[test]
    fn periodic_rehandshake_is_120s() {
        // Defect 2: a lost periodic reply / other sender desyncs keys; refresh more often.
        assert_eq!(REHANDSHAKE_EVERY, Duration::from_secs(120));
    }

    /// A link with a (fake) session key aimed at a local sink socket; no handshake due.
    fn sink_link() -> (Link, UdpSocket) {
        let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut link = Link::open_to(sink.local_addr().unwrap(), 0, "dev", [7; 16]).unwrap();
        link.key = Some([1; 16]);
        link.healthy = true;
        link.next_hs = Instant::now() + Duration::from_secs(3600);
        (link, sink)
    }

    #[test]
    fn unhealthy_link_only_resends_once_per_second() {
        // Defect 7: with a (probably dead) key, colour changes must not trigger 15 sends/s.
        let (mut link, _sink) = sink_link();
        link.healthy = false;
        let map = SegmentMap::identity(4).unwrap();
        let t = Instant::now();
        assert!(link.push(&[[0, 0, 0]; 4], &map, t).unwrap(), "first push sends");
        assert!(!link.push(&[[200, 0, 0]; 4], &map, t + Duration::from_millis(100)).unwrap(), "change ignored");
        assert!(!link.push(&[[0, 200, 0]; 4], &map, t + Duration::from_millis(900)).unwrap(), "change ignored");
        assert!(link.push(&[[0, 200, 0]; 4], &map, t + Duration::from_millis(1000)).unwrap(), "1 s resend");
        // Healthy again: changes are sent at once.
        link.healthy = true;
        assert!(link.push(&[[0, 0, 200]; 4], &map, t + Duration::from_millis(1050)).unwrap());
    }

    #[test]
    fn shutdown_does_one_short_handshake_then_black_with_old_key() {
        // Defect 2: on shutdown, refresh the key first; when the strip does not answer, still
        // send black with the old key, all within systemd's 5 s stop budget.
        let (mut link, sink) = sink_link();
        let t = Instant::now();
        link.shutdown_blackout(16).unwrap();
        assert!(t.elapsed() < Duration::from_millis(2000), "{:?}", t.elapsed());
        sink.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut types = vec![];
        let mut buf = [0u8; 2048];
        while let Ok((n, _)) = sink.recv_from(&mut buf) {
            types.push(proto::parse_header(&buf[..n]).map(|(t, _)| t));
        }
        let c = Some(proto::TYPE_COLOUR);
        assert_eq!(types, vec![Some(proto::TYPE_HANDSHAKE_REQUEST), c, c, c]);
    }

    #[test]
    fn stop_flag_interrupts_running_handshake() {
        // Defect 11: SIGTERM must not wait out a 3 s handshake (systemd TimeoutStopSec=5 also
        // has to cover the shutdown handshake).
        let (mut link, _sink) = sink_link();
        let stop = Arc::new(AtomicBool::new(false));
        link.set_stop_flag(Arc::clone(&stop));
        let s2 = Arc::clone(&stop);
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            s2.store(true, Ordering::Relaxed);
        });
        let t = Instant::now();
        assert!(link.handshake_once(t).is_err());
        assert!(t.elapsed() < Duration::from_millis(800), "{:?}", t.elapsed());
        setter.join().unwrap();
    }

    #[test]
    fn entering_off_requests_a_rate_limited_handshake() {
        // Defect 2: going dark refreshes the key first, but never < MIN_HANDSHAKE_GAP after the
        // previous handshake (each one revokes the previous key).
        let (mut link, _sink) = sink_link();
        let now = Instant::now() + Duration::from_secs(100);
        link.last_hs_attempt = Some(now - Duration::from_secs(10));
        assert!(!link.handshake_due(now));
        link.request_handshake(now);
        assert!(link.handshake_due(now));
        link.last_hs_attempt = Some(now - Duration::from_secs(1));
        assert!(!link.handshake_due(now), "5 s rule");
        assert!(link.handshake_due(now + Duration::from_secs(4)));
        // Unhealthy: the failure backoff governs, a request changes nothing.
        let (mut link, _sink) = sink_link();
        link.healthy = false;
        link.request_handshake(now);
        assert!(!link.handshake_due(now));
    }

    #[test]
    fn send_error_backs_off() {
        // Defect 3: a send error (here EACCES: broadcast without SO_BROADCAST, never leaves the
        // host) must not be retried on every 15 Hz tick.
        let mut link = Link::open_to(SocketAddr::from(([255, 255, 255, 255], proto::PORT)), 0, "dev", [7; 16]).unwrap();
        link.key = Some([1; 16]);
        link.healthy = true;
        link.next_hs = Instant::now() + Duration::from_secs(3600);
        let map = SegmentMap::identity(4).unwrap();
        let t = Instant::now();
        assert!(link.push(&[[1, 2, 3]; 4], &map, t).is_err());
        let r = link.push(&[[90, 2, 3]; 4], &map, t + Duration::from_millis(70));
        assert!(matches!(r, Ok(false)), "next tick must back off, got {r:?}");
        assert!(link.push(&[[90, 2, 3]; 4], &map, t + Duration::from_millis(1100)).is_err(), "retry after 1 s");
    }

    #[test]
    fn change_threshold() {
        let a = vec![[10, 10, 10]; 3];
        assert!(!colours_changed(&a, &a));
        assert!(!colours_changed(&a, &[[12, 8, 10]; 3]));
        assert!(colours_changed(&a, &[[13, 10, 10]; 3]));
        assert!(colours_changed(&a, &[[10, 10, 10]; 4]));
    }
}
