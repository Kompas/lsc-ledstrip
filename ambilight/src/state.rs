//! What the strip should show right now: pure decision logic plus a timer-file reader.
//!
//! The timer file is `/run/kids-timer/current` written by `kids-timer start`:
//! line 1 = epoch deadline, line 2 = overlay message (ignored here). The file is
//! removed on cancel and ~5 s after the deadline, right before poweroff.

use crate::config::PulseMode;
use std::path::Path;
use std::time::{Duration, Instant};

/// A deadline further in the past than this is a stale timer file (e.g. the poweroff after the
/// deadline never happened), not "time is up".
pub const STALE_DEADLINE_S: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Ambilight,
    OrangePulse { remaining_s: u64 },
    Red,
}

#[derive(Debug, Clone, Copy)]
pub struct Inputs {
    /// Epoch seconds.
    pub now: u64,
    pub deadline: Option<u64>,
    pub session_up: bool,
    pub static_for_s: u64,
}

/// Priority: no session -> Off; deadline passed (at most `STALE_DEADLINE_S` ago) -> Red;
/// inside warn window -> OrangePulse; static screen -> Off; otherwise Ambilight. Timer warnings
/// beat the static-screen rule. A deadline more than `STALE_DEADLINE_S` in the past is ignored.
pub fn decide(i: &Inputs, warn_s: u64, static_off_s: u64) -> Mode {
    if !i.session_up {
        return Mode::Off;
    }
    let deadline = i.deadline.filter(|d| d.saturating_add(STALE_DEADLINE_S) >= i.now);
    if let Some(d) = deadline {
        if d <= i.now {
            return Mode::Red;
        }
        let remaining_s = d - i.now;
        if remaining_s <= warn_s {
            return Mode::OrangePulse { remaining_s };
        }
    }
    if i.static_for_s >= static_off_s {
        return Mode::Off;
    }
    Mode::Ambilight
}

/// Static-screen detection on the raw segment colours: the screen counts as changed only when
/// a segment colour moved by more than `link::CHANGE_THRESHOLD` since the last change moment.
/// Compositor damage alone (panel clock, blinking cursor, small overlays) does not count.
#[derive(Debug, Clone)]
pub struct StaticTracker {
    reference: Option<Vec<[u8; 3]>>,
    since: Instant,
}

impl StaticTracker {
    pub fn new(now: Instant) -> Self {
        StaticTracker { reference: None, since: now }
    }

    /// Feed the raw (unsmoothed) segment colours of a new frame.
    pub fn observe(&mut self, raw: &[[u8; 3]], now: Instant) {
        let changed = match &self.reference {
            Some(r) => crate::link::colours_changed(r, raw),
            None => true,
        };
        if changed {
            self.reference = Some(raw.to_vec());
            self.since = now;
        }
    }

    /// Start over (e.g. the display session came back).
    pub fn reset(&mut self, now: Instant) {
        self.reference = None;
        self.since = now;
    }

    pub fn static_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since)
    }
}

/// First line of the timer file as an epoch deadline. Missing/garbage/empty -> None.
pub fn read_deadline(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    text.lines().next()?.trim().parse::<u64>().ok()
}

const ORANGE: [f32; 3] = [255.0, 100.0, 0.0];
const RED_SCALE: f32 = 0.7;

/// Pulse brightness in 0.25..=1.0; trough at t=0, peak at half a period.
fn pulse_brightness(t_ms: u64, period_ms: u64) -> f32 {
    let phase = (t_ms % period_ms) as f32 / period_ms as f32;
    let wave = 0.5 - 0.5 * (std::f32::consts::TAU * phase).cos();
    0.25 + 0.75 * wave
}

fn q(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

/// Colours for `n` segments. `ambilight` is only used by `Ambilight` and blended pulses;
/// missing segments are treated as black.
pub fn overlay(
    mode: &Mode,
    ambilight: &[[u8; 3]],
    n: usize,
    t_ms: u64,
    pulse_mode: PulseMode,
) -> Vec<[u8; 3]> {
    match *mode {
        Mode::Off => vec![[0; 3]; n],
        Mode::Ambilight => (0..n).map(|k| ambilight.get(k).copied().unwrap_or([0; 3])).collect(),
        Mode::Red => vec![[q(255.0 * RED_SCALE), 0, 0]; n],
        Mode::OrangePulse { remaining_s } => {
            let period = if remaining_s <= 60 { 1200 } else { 2000 };
            let b = pulse_brightness(t_ms, period);
            let o = [q(ORANGE[0] * b), q(ORANGE[1] * b), q(ORANGE[2] * b)];
            (0..n)
                .map(|k| match pulse_mode {
                    PulseMode::Full => o,
                    PulseMode::Blend => {
                        let a = ambilight.get(k).copied().unwrap_or([0; 3]);
                        let mix = |x: u8, y: u8| ((x as u16 + y as u16 + 1) / 2) as u8;
                        [mix(a[0], o[0]), mix(a[1], o[1]), mix(a[2], o[2])]
                    }
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn inp(remaining: Option<i64>, session_up: bool, static_for_s: u64) -> Inputs {
        let now = 1_000_000u64;
        Inputs {
            now,
            deadline: remaining.map(|r| (now as i64 + r) as u64),
            session_up,
            static_for_s,
        }
    }

    #[test]
    fn decide_table() {
        use Mode::*;
        let cases: Vec<(Inputs, Mode)> = vec![
            (inp(Some(301), true, 0), Ambilight),
            (inp(Some(300), true, 0), OrangePulse { remaining_s: 300 }),
            (inp(Some(1), true, 0), OrangePulse { remaining_s: 1 }),
            (inp(Some(0), true, 0), Red),
            (inp(Some(-5), true, 0), Red),
            // Defect 6: a deadline more than 60 s in the past is a stale file, not "time is up".
            (inp(Some(-60), true, 0), Red),
            (inp(Some(-61), true, 0), Ambilight),
            (inp(Some(-86_400), true, 0), Ambilight),
            (inp(Some(-86_400), true, 300), Off),
            (inp(None, true, 0), Ambilight),
            (inp(Some(0), false, 0), Off),
            (inp(Some(100), false, 0), Off),
            (inp(None, true, 300), Off),
            (inp(None, true, 299), Ambilight),
            (inp(Some(100), true, 300), OrangePulse { remaining_s: 100 }),
            (inp(Some(0), true, 9999), Red),
        ];
        for (i, want) in cases {
            assert_eq!(decide(&i, 300, 300), want, "{:?}", i);
        }
    }

    #[test]
    fn static_tracker_ignores_damage_without_colour_change() {
        // Defect 1: a panel clock / blinking cursor damages the screen every second but leaves the
        // 16 segment colours (nearly) unchanged: the screen must still count as static.
        use std::time::{Duration, Instant};
        let s0 = Duration::from_secs;
        let t0 = Instant::now();
        let base = vec![[10u8, 10, 10]; 16];
        let mut st = StaticTracker::new(t0);
        st.observe(&base, t0);
        for k in 1..=400u64 {
            let mut c = base.clone();
            c[k as usize % 16] = [12, 8, 10]; // within the change threshold
            st.observe(&c, t0 + s0(k));
        }
        assert!(st.static_for(t0 + s0(400)) >= s0(400), "{:?}", st.static_for(t0 + s0(400)));
        // Slow drift is measured against the colours at the last change moment, not the
        // previous frame: 1 step per frame adds up to a real change.
        let mut c = base.clone();
        c[3] = [40, 10, 10];
        st.observe(&c, t0 + s0(401));
        assert_eq!(st.static_for(t0 + s0(401)), s0(0));
        assert_eq!(st.static_for(t0 + s0(420)), s0(19));
        st.reset(t0 + s0(500));
        assert_eq!(st.static_for(t0 + s0(500)), s0(0));
    }

    static N: AtomicU32 = AtomicU32::new(0);
    fn tmp(content: Option<&[u8]>) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "amb-state-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_file(&p);
        if let Some(c) = content {
            std::fs::write(&p, c).unwrap();
        }
        p
    }

    #[test]
    fn read_deadline_cases() {
        let cases: Vec<(Option<&[u8]>, Option<u64>)> = vec![
            (Some(b"1767225600"), Some(1767225600)),
            (Some(b"1767225600\n"), Some(1767225600)),
            (Some(b"1767225600\nBijna tijd! Rond maar af.\n"), Some(1767225600)),
            (Some(b"  42 \r\n"), Some(42)),
            (Some(b"soon\n123\n"), None),
            (Some(b"-5\n"), None),
            (Some(b"\xff\xfe"), None),
            (Some(b""), None),
            (Some(b"\n"), None),
            (None, None),
        ];
        for (content, want) in cases {
            let p = tmp(content);
            assert_eq!(read_deadline(&p), want, "{:?}", content.map(String::from_utf8_lossy));
            let _ = std::fs::remove_file(&p);
        }
        // A directory in place of the file must not panic either.
        assert_eq!(read_deadline(&std::env::temp_dir()), None);
    }

    fn lum(c: [u8; 3]) -> u32 {
        c[0] as u32 + c[1] as u32 + c[2] as u32
    }

    #[test]
    fn pulse_peak_vs_trough() {
        let m = Mode::OrangePulse { remaining_s: 200 };
        let trough = overlay(&m, &[], 4, 0, PulseMode::Full);
        let peak = overlay(&m, &[], 4, 1000, PulseMode::Full);
        assert!(lum(peak[0]) >= 3 * lum(trough[0]), "{:?} {:?}", peak, trough);
        assert_eq!(peak[0], [255, 100, 0]);
        assert!(trough.iter().all(|c| *c == trough[0]));
        // Period is 2 s: same phase after 2000 ms.
        assert_eq!(overlay(&m, &[], 4, 2000, PulseMode::Full), trough);
        // Faster in the last minute: 1.2 s period.
        let m2 = Mode::OrangePulse { remaining_s: 30 };
        assert_eq!(overlay(&m2, &[], 1, 600, PulseMode::Full)[0], [255, 100, 0]);
        assert_eq!(overlay(&m2, &[], 1, 1200, PulseMode::Full), overlay(&m2, &[], 1, 0, PulseMode::Full));
    }

    #[test]
    fn overlay_modes_and_length() {
        let amb = vec![[10, 20, 30]; 5];
        assert_eq!(overlay(&Mode::Off, &amb, 7, 0, PulseMode::Full), vec![[0; 3]; 7]);
        assert_eq!(overlay(&Mode::Ambilight, &amb, 5, 0, PulseMode::Full), amb);
        assert_eq!(overlay(&Mode::Red, &amb, 3, 0, PulseMode::Full), vec![[179, 0, 0]; 3]);
        let blend = overlay(&Mode::OrangePulse { remaining_s: 100 }, &[[200, 0, 0]], 2, 1000, PulseMode::Blend);
        assert_eq!(blend[0], [228, 50, 0]); // 50/50 of (200,0,0) and (255,100,0)
        assert_eq!(blend[1], [128, 50, 0]); // missing ambilight segment = black
        for m in [Mode::Off, Mode::Ambilight, Mode::Red, Mode::OrangePulse { remaining_s: 10 }] {
            for pm in [PulseMode::Full, PulseMode::Blend] {
                for n in [0usize, 1, 5, 16] {
                    assert_eq!(overlay(&m, &amb, n, 12345, pm).len(), n);
                }
            }
        }
    }
}
