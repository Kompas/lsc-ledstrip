//! TOML configuration and layout validation.
use serde::Deserialize;
use std::path::Path;

pub const MAX_SEGMENTS: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config {0}: {1}")]
    Io(String, std::io::Error),
    /// Position, key name and a scrubbed message only: never the raw source (the local key).
    #[error("invalid TOML: {0}")]
    Parse(String),
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum From {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PulseMode {
    Full,
    Blend,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Strip {
    pub ip: String,
    pub dev_id: String,
    pub local_key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Run {
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_static_off")]
    pub static_off_s: u32,
    #[serde(default = "default_brightness")]
    pub brightness_max: f32,
}

impl Default for Run {
    fn default() -> Self {
        Run { fps: default_fps(), static_off_s: default_static_off(), brightness_max: default_brightness() }
    }
}

fn default_fps() -> u32 { 10 }
fn default_static_off() -> u32 { 300 }
fn default_brightness() -> f32 { 1.0 }
fn default_warn() -> u32 { 300 }
fn default_pulse() -> PulseMode { PulseMode::Full }

#[derive(Debug, Clone, Deserialize)]
pub struct Timer {
    #[serde(default = "default_warn")]
    pub warn_s: u32,
    #[serde(default = "default_pulse")]
    pub pulse_mode: PulseMode,
}

impl Default for Timer {
    fn default() -> Self {
        Timer { warn_s: default_warn(), pulse_mode: default_pulse() }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct LayoutEntry {
    pub edge: Edge,
    pub count: usize,
    pub from: From,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub strip: Strip,
    #[serde(default)]
    pub run: Run,
    #[serde(default)]
    pub timer: Timer,
    pub layout: Vec<LayoutEntry>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let cfg: Config = toml::from_str(text).map_err(|e| parse_error(text, &e))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Io(path.display().to_string(), e))?;
        Config::parse(&text)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        if self.strip.ip.parse::<std::net::IpAddr>().is_err() {
            return bad(format!("strip.ip {:?} is not an IP address", self.strip.ip));
        }
        if self.strip.dev_id.trim().is_empty() {
            return bad("strip.dev_id must not be empty".into());
        }
        if self.strip.local_key.len() != 16 {
            return bad(format!(
                "strip.local_key must be exactly 16 bytes, got {}",
                self.strip.local_key.len()
            ));
        }
        if !(1..=30).contains(&self.run.fps) {
            return bad(format!("run.fps must be 1..=30, got {}", self.run.fps));
        }
        let total = self.total_segments();
        if total < 1 {
            return bad("layout must define at least 1 segment in total".into());
        }
        if total > MAX_SEGMENTS {
            return bad(format!(
                "layout defines {total} segments, but the strip has at most {MAX_SEGMENTS}"
            ));
        }
        for (i, l) in self.layout.iter().enumerate() {
            let ok = match l.edge {
                Edge::Left | Edge::Right => matches!(l.from, From::Top | From::Bottom),
                Edge::Top | Edge::Bottom => matches!(l.from, From::Left | From::Right),
            };
            if !ok {
                return bad(format!(
                    "layout[{i}]: `from = {:?}` is not valid for edge {:?} (left/right edges take top|bottom, top/bottom edges take left|right)",
                    l.from, l.edge
                ));
            }
        }
        Ok(())
    }

    /// Total number of segments across all layout entries.
    pub fn total_segments(&self) -> usize {
        self.layout.iter().map(|l| l.count).sum()
    }
}

/// Keys and tables this config knows; only these names are ever echoed in a parse error.
const KNOWN_NAMES: &[&str] = &[
    "strip", "run", "timer", "layout", "ip", "dev_id", "local_key", "fps", "static_off_s",
    "brightness_max", "warn_s", "pulse_mode", "edge", "count", "from",
];

/// The config key (or table) a source line is about, if it is a known one.
fn key_name(line: &str) -> Option<&'static str> {
    let l = line.trim();
    let name = if l.starts_with('[') {
        l.trim_start_matches('[').split(']').next()?
    } else {
        l.split('=').next()?
    };
    let name = name.trim();
    KNOWN_NAMES.iter().copied().find(|k| *k == name)
}

/// Replace every `"..."` fragment (string values) with `"…"`.
fn redact_quoted(msg: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in msg.chars() {
        if c == '"' {
            if inside {
                out.push_str("…\"");
            } else {
                out.push('"');
            }
            inside = !inside;
        } else if !inside {
            out.push(c);
        }
    }
    if inside {
        out.push('…');
    }
    out
}

/// Turn a TOML error into line/column + key name + a scrubbed message. The raw source, and
/// anything that could be (part of) the local key, never ends up in the text.
fn parse_error(text: &str, e: &toml::de::Error) -> ConfigError {
    let Some(span) = e.span() else {
        return ConfigError::Parse("syntax error (position unknown)".into());
    };
    let start = span.start.min(text.len());
    let before = text.get(..start).unwrap_or("");
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    let src_line = text.lines().nth(line - 1).unwrap_or("");
    let key = key_name(src_line);
    let mut out = format!("line {line}, column {col}");
    if let Some(k) = key {
        out.push_str(&format!(" (key `{k}`)"));
    }
    // The message itself is only kept when it cannot carry the key: not on a local_key line,
    // string values redacted, and never when it still contains a local_key value from the source.
    if key != Some("local_key") && !src_line.contains("local_key") {
        let msg = redact_quoted(e.message().trim());
        let leaks = text.lines().filter(|l| l.contains("local_key")).any(|l| {
            let v = l.split_once('=').map_or("", |(_, v)| v);
            let v = v.trim().trim_matches(|c| matches!(c, '"' | '\'' | '[' | ']'));
            v.split_whitespace().next().is_some_and(|tok| tok.len() >= 4 && msg.contains(tok))
        });
        if !leaks && !msg.is_empty() {
            out.push_str(": ");
            out.push_str(&msg);
        }
    }
    ConfigError::Parse(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../ambilight.example.toml");

    /// Build a config with the given layout tables appended.
    fn with_layout(layout: &str) -> String {
        format!(
            "[strip]\nip = \"1.2.3.4\"\ndev_id = \"abc\"\nlocal_key = \"0123456789abcdef\"\n{layout}"
        )
    }

    fn err(text: &str) -> String {
        Config::parse(text).expect_err("expected rejection").to_string()
    }

    #[test]
    fn example_config_parses_and_validates() {
        let c = Config::parse(EXAMPLE).expect("example must be valid");
        assert_eq!(c.total_segments(), 16);
        assert_eq!(c.run.fps, 10);
        assert_eq!(c.timer.pulse_mode, PulseMode::Full);
    }

    #[test]
    fn sum_over_16_rejected() {
        let t = with_layout("[[layout]]\nedge=\"top\"\ncount=17\nfrom=\"left\"\n");
        assert!(err(&t).contains("16"), "{}", err(&t));
    }

    #[test]
    fn sum_zero_rejected() {
        let t = with_layout("[[layout]]\nedge=\"top\"\ncount=0\nfrom=\"left\"\n");
        assert!(err(&t).contains("at least 1"), "{}", err(&t));
        assert!(Config::parse(&with_layout("layout = []\n")).is_err());
    }

    #[test]
    fn unknown_edge_rejected() {
        let t = with_layout("[[layout]]\nedge=\"diagonal\"\ncount=4\nfrom=\"left\"\n");
        assert!(err(&t).contains("diagonal"), "{}", err(&t));
    }

    #[test]
    fn bad_from_rejected() {
        let t = with_layout("[[layout]]\nedge=\"left\"\ncount=4\nfrom=\"left\"\n");
        assert!(err(&t).contains("from"), "{}", err(&t));
        let t = with_layout("[[layout]]\nedge=\"top\"\ncount=4\nfrom=\"top\"\n");
        assert!(err(&t).contains("from"), "{}", err(&t));
    }

    #[test]
    fn key_length_rejected() {
        let t = with_layout("[[layout]]\nedge=\"top\"\ncount=4\nfrom=\"left\"\n")
            .replace("0123456789abcdef", "short");
        assert!(err(&t).contains("local_key"), "{}", err(&t));
    }

    #[test]
    fn fps_and_dev_id_rejected() {
        let base = with_layout("[[layout]]\nedge=\"top\"\ncount=4\nfrom=\"left\"\n");
        assert!(err(&format!("{base}\n[run]\nfps = 31\n")).contains("fps"));
        assert!(err(&base.replace("dev_id = \"abc\"", "dev_id = \"\"")).contains("dev_id"));
    }

    #[test]
    fn parse_error_never_echoes_secret() {
        // Defect 10: the journal must never see the local key, whatever is malformed.
        let secret = "S3cr3tK3yS3cr3tK";
        let head = "[strip]\nip = \"1.2.3.4\"\ndev_id = \"abc\"\n";
        let tail = "\n[[layout]]\nedge=\"top\"\ncount=4\nfrom=\"left\"\n";
        let cases = [
            format!("{head}local_key = \"{secret}{tail}"),      // unterminated string
            format!("{head}local_key = {secret}{tail}"),         // bare value
            format!("{head}local_key = [\"{secret}\"]{tail}"),   // wrong type
            format!("{head}local_key = \"{secret}\" x{tail}"),   // trailing garbage
            format!("{head}{secret}{tail}"),                     // stray line
            format!("{head}local_key = \"{secret}\"\n[run]\nfps = \"{secret}\"{tail}"),
        ];
        for text in &cases {
            let e = err(text);
            assert!(!e.contains(secret), "secret echoed: {e}");
            assert!(!e.contains("S3cr3t"), "part of secret echoed: {e}");
            assert!(e.contains("line"), "no position: {e}");
        }
    }

    #[test]
    fn bad_ip_rejected() {
        // Defect 12: a bad strip.ip is a config error (exit 78), not a runtime error.
        let t = with_layout("[[layout]]\nedge=\"top\"\ncount=4\nfrom=\"left\"\n").replace("1.2.3.4", "nonsense");
        assert!(err(&t).contains("strip.ip"), "{}", err(&t));
    }
}
