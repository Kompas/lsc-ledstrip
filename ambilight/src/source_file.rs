//! Frame sources that need no display: a PNG file and a colour test pattern.

use crate::capture::{Capture, Frame, FrameSource, PixelFormat};
use anyhow::{Context, Result};
use std::path::Path;

/// Yields one PNG once, then `Capture::Unchanged` forever.
pub struct ImageFile {
    frame: Frame,
    first: bool,
}

impl ImageFile {
    pub fn open(path: &Path) -> Result<Self> {
        let img = image::open(path)
            .with_context(|| format!("loading {}", path.display()))?
            .to_rgba8();
        let (width, height) = img.dimensions();
        let frame = Frame { width, height, stride: width * 4, format: PixelFormat::Rgbx, data: img.into_raw() };
        Ok(ImageFile { frame, first: true })
    }
}

impl FrameSource for ImageFile {
    fn next(&mut self) -> Result<Capture> {
        if std::mem::replace(&mut self.first, false) {
            Ok(Capture::Frame { frame: self.frame.clone() })
        } else {
            Ok(Capture::Unchanged)
        }
    }
}

const PATTERN: [[u8; 3]; 3] = [[255, 0, 0], [0, 255, 0], [0, 0, 255]];

/// Cycles full-screen red, green, blue every `period` calls (`Unchanged` in between).
pub struct TestPattern {
    width: u32,
    height: u32,
    period: u32,
    calls: u32,
}

impl TestPattern {
    pub fn new(width: u32, height: u32, period: u32) -> Self {
        TestPattern { width, height, period, calls: 0 }
    }
}

impl FrameSource for TestPattern {
    fn next(&mut self) -> Result<Capture> {
        let period = self.period.max(1);
        let call = self.calls;
        self.calls = self.calls.wrapping_add(1);
        if !call.is_multiple_of(period) {
            return Ok(Capture::Unchanged);
        }
        let rgb = PATTERN[(call / period % 3) as usize];
        let mut data = Vec::with_capacity((self.width * self.height * 4) as usize);
        for _ in 0..self.width * self.height {
            data.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 0]);
        }
        let frame = Frame { width: self.width, height: self.height, stride: self.width * 4, format: PixelFormat::Rgbx, data };
        Ok(Capture::Frame { frame })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (frame, true) for a new frame, (None, false) for `Unchanged`.
    fn unpack(c: Capture) -> (Option<Frame>, bool) {
        match c {
            Capture::Frame { frame } => (Some(frame), true),
            Capture::Unchanged => (None, false),
            Capture::NoDisplay => panic!("unexpected NoDisplay"),
        }
    }

    #[test]
    fn image_file_yields_png_once_changed() {
        let path = std::env::temp_dir().join(format!("amb-test-{}.png", std::process::id()));
        let mut img = image::RgbaImage::new(4, 2);
        for (x, _y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([x as u8 * 10, 20, 30, 255]);
        }
        img.save(&path).unwrap();
        let mut src = ImageFile::open(&path).unwrap();
        let (f, changed) = unpack(src.next().unwrap());
        assert!(changed);
        let f = f.unwrap();
        assert_eq!((f.width, f.height, f.format), (4, 2, PixelFormat::Rgbx));
        assert_eq!(f.rgb(3, 1), [30, 20, 30]);
        // Defect 5: no copy of the whole frame on every tick; the caller reuses what it has.
        for _ in 0..3 {
            assert!(matches!(src.next().unwrap(), Capture::Unchanged));
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn image_file_missing_is_error() {
        assert!(ImageFile::open(Path::new("/nonexistent/x.png")).is_err());
    }

    #[test]
    fn test_pattern_cycles_rgb() {
        let mut src = TestPattern::new(8, 4, 2);
        let mut seen = vec![];
        let mut last = None;
        for _ in 0..8 {
            let (f, changed) = unpack(src.next().unwrap());
            if let Some(f) = f {
                assert_eq!(f.format, PixelFormat::Rgbx);
                assert_eq!((f.width, f.height), (8, 4));
                last = Some(f);
            }
            seen.push((last.as_ref().unwrap().rgb(0, 0), changed));
        }
        let r = [255, 0, 0];
        let g = [0, 255, 0];
        let b = [0, 0, 255];
        assert_eq!(
            seen,
            vec![(r, true), (r, false), (g, true), (g, false), (b, true), (b, false), (r, true), (r, false)]
        );
        // whole frame is one colour
        let f = last.unwrap();
        assert_eq!(f.rgb(7, 3), f.rgb(0, 0));
    }
}
