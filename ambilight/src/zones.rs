//! Zones: screen frame -> per-segment colours, plus the post-processing pipeline.

use crate::capture::{Frame, PixelFormat, Rect};
use crate::config::{Edge, From as Origin, LayoutEntry};

/// Depth of an edge band as a fraction of the perpendicular dimension.
///
/// 8 % (154 px left/right, 86 px top at 1080p) instead of the earlier 12 %: the strip should
/// follow what is at the very edge of the picture, and Hyperion's classic layout uses the same
/// order of depth (8 % horizontal, 5 % vertical). Each band still averages thousands of pixels,
/// so colours stay stable. Thinner bands also cut the per-frame copy out of the capture buffer
/// by a third, the largest CPU cost left in the daemon.
pub const BAND_DEPTH: f32 = 0.08;
/// Roughly the maximum number of samples along a band (columns of top/bottom, per segment).
pub const MAX_SAMPLES_PER_AXIS: u32 = 64;
/// Rows are sampled on a frame-wide grid: every `row_step(h)`-th row (about 256 rows per
/// frame height), so a capture source can copy just those rows (`Rect::y_step`).
pub const ROWS_PER_HEIGHT: u32 = 256;
/// A raw colour whose max channel is below this becomes pure black.
pub const BLACK_THRESHOLD: u8 = 12;
/// Saturation multiplier (1.0 = unchanged); averaged colours look washed out on LEDs.
pub const SATURATION_BOOST: f32 = 1.2;

/// Band depth in pixels for a perpendicular dimension (at least 1).
fn band_depth(dim: u32) -> u32 {
    ((dim as f32 * BAND_DEPTH).round() as u32).clamp(1, dim.max(1))
}

/// Row sampling step for a frame of height `h`: only rows `y % row_step(h) == 0` are read.
/// Every segment span (at most 16 per edge) and every band is at least this tall, so each
/// region has sampled rows.
pub fn row_step(h: u32) -> u32 {
    (h / ROWS_PER_HEIGHT).max(1)
}

/// The pixels `segment_colours` reads for `edges` on a `w` x `h` frame: one rectangle per
/// distinct edge (left/right full height, top/bottom full width), of which only every
/// `y_step`-th row. Capture sources may copy only these.
pub fn band_rects(w: u32, h: u32, edges: &[Edge]) -> Vec<Rect> {
    let (dx, dy, y_step) = (band_depth(w), band_depth(h), row_step(h));
    let mut out: Vec<Rect> = Vec::new();
    for e in [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom] {
        if !edges.contains(&e) {
            continue;
        }
        out.push(match e {
            Edge::Left => Rect { x0: 0, x1: dx, y0: 0, y1: h, y_step },
            Edge::Right => Rect { x0: w.saturating_sub(dx), x1: w, y0: 0, y1: h, y_step },
            Edge::Top => Rect { x0: 0, x1: w, y0: 0, y1: dy, y_step },
            Edge::Bottom => Rect { x0: 0, x1: w, y0: h.saturating_sub(dy), y1: h, y_step },
        });
    }
    out
}

/// Pixel range `[s, e)` of span `i` of `n` equal spans over `[start, start + len)`; never empty.
fn span(start: u32, len: u32, i: usize, n: usize) -> (u32, u32) {
    let (len64, i64_, n64) = (len as u64, i as u64, n as u64);
    let end = start + len;
    let s = (start + (len64 * i64_ / n64) as u32).min(end.saturating_sub(1));
    let e = (start + (len64 * (i64_ + 1) / n64) as u32).max(s + 1).min(end.max(s + 1));
    (s, e)
}

/// Mean RGB over `[x0,x1) x [y0,y1)`: at most ~64 columns, rows on the `row_step` grid.
fn mean_region(frame: &Frame, x0: u32, x1: u32, y0: u32, y1: u32) -> [u8; 3] {
    let (ri, gi, bi) = match frame.format {
        PixelFormat::Bgrx => (2, 1, 0),
        PixelFormat::Rgbx => (0, 1, 2),
    };
    let step_x = (x1 - x0).div_ceil(MAX_SAMPLES_PER_AXIS).max(1) as usize;
    let step_y = row_step(frame.height);
    let stride = frame.stride as usize;
    let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
    for y in (y0.next_multiple_of(step_y) as usize..y1 as usize).step_by(step_y as usize) {
        let row = &frame.data[y * stride..];
        for x in (x0 as usize..x1 as usize).step_by(step_x) {
            let p = &row[x * 4..x * 4 + 3];
            sr += p[ri] as u32;
            sg += p[gi] as u32;
            sb += p[bi] as u32;
            n += 1;
        }
    }
    if n == 0 {
        return [0, 0, 0]; // cannot happen for spans built by segment_colours (see row_step)
    }
    let avg = |s: u32| ((s + n / 2) / n) as u8;
    [avg(sr), avg(sg), avg(sb)]
}

/// Mean colour of each layout segment, in layout order.
///
/// Vertical edges (left/right) span the full height; horizontal edges (top/bottom) span the
/// width between the two vertical bands, so the corners belong to the vertical edges only.
pub fn segment_colours(frame: &Frame, layout: &[LayoutEntry]) -> Vec<[u8; 3]> {
    let total: usize = layout.iter().map(|e| e.count).sum();
    if frame.width == 0 || frame.height == 0 {
        return vec![[0, 0, 0]; total];
    }
    let (w, h) = (frame.width, frame.height);
    let (dx, dy) = (band_depth(w), band_depth(h));
    let mut out = Vec::with_capacity(total);
    for e in layout {
        let n = e.count;
        let vertical = matches!(e.edge, Edge::Left | Edge::Right);
        let reversed = if vertical { e.from == Origin::Bottom } else { e.from == Origin::Right };
        for k in 0..n {
            let i = if reversed { n - 1 - k } else { k };
            let (x0, x1, y0, y1) = match e.edge {
                Edge::Left => {
                    let (a, b) = span(0, h, i, n);
                    (0, dx, a, b)
                }
                Edge::Right => {
                    let (a, b) = span(0, h, i, n);
                    (w - dx, w, a, b)
                }
                Edge::Top | Edge::Bottom => {
                    let inner = w.saturating_sub(2 * dx).max(1);
                    let off = if inner == 1 { 0 } else { dx };
                    let (a, b) = span(off, inner, i, n);
                    if e.edge == Edge::Top { (a, b, 0, dy) } else { (a, b, h - dy, h) }
                }
            };
            out.push(mean_region(frame, x0, x1, y0, y1));
        }
    }
    out
}

/// Post-processing between zone colours and the strip: saturation boost, brightness cap,
/// exponential smoothing and black snapping.
pub struct Pipeline {
    brightness_max: f32,
    smoothing: f32,
    state: Vec<[f32; 3]>,
}

impl Pipeline {
    /// `brightness_max` in 0..=1 scales output; `smoothing` in 0..1 is the weight of the previous
    /// frame (0 = no smoothing).
    pub fn new(brightness_max: f32, smoothing: f32) -> Self {
        Pipeline { brightness_max: brightness_max.clamp(0.0, 1.0), smoothing: smoothing.clamp(0.0, 0.999), state: Vec::new() }
    }

    pub fn apply(&mut self, raw: &[[u8; 3]]) -> Vec<[u8; 3]> {
        if self.state.len() != raw.len() {
            self.state.clear();
        }
        let first = self.state.is_empty();
        let mut out = Vec::with_capacity(raw.len());
        for (i, c) in raw.iter().enumerate() {
            let black = c.iter().copied().max().unwrap_or(0) < BLACK_THRESHOLD;
            let target = if black { [0.0; 3] } else { self.shape(*c) };
            if first {
                self.state.push(target);
            } else {
                let s = &mut self.state[i];
                for k in 0..3 {
                    s[k] = s[k] * self.smoothing + target[k] * (1.0 - self.smoothing);
                }
                // Exponential decay never reaches zero; snap a fading-out segment to off.
                if black && s.iter().cloned().fold(0.0, f32::max) < BLACK_THRESHOLD as f32 {
                    *s = [0.0; 3];
                }
            }
            let s = self.state[i];
            out.push([q(s[0]), q(s[1]), q(s[2])]);
        }
        out
    }

    /// Saturation boost around luma, then brightness cap.
    fn shape(&self, c: [u8; 3]) -> [f32; 3] {
        let [r, g, b] = [c[0] as f32, c[1] as f32, c[2] as f32];
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        let f = |v: f32| (luma + (v - luma) * SATURATION_BOOST).clamp(0.0, 255.0) * self.brightness_max;
        [f(r), f(g), f(b)]
    }
}

fn q(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band(dim: u32) -> u32 {
        ((dim as f32 * BAND_DEPTH).round() as u32).max(1)
    }

    fn entry(edge: Edge, count: usize, from: Origin) -> LayoutEntry {
        LayoutEntry { edge, count, from }
    }

    fn example_layout() -> Vec<LayoutEntry> {
        vec![
            entry(Edge::Left, 4, Origin::Bottom),
            entry(Edge::Top, 8, Origin::Left),
            entry(Edge::Right, 4, Origin::Top),
        ]
    }

    fn make_frame(
        w: u32,
        h: u32,
        extra_stride: u32,
        format: PixelFormat,
        px: impl Fn(u32, u32) -> [u8; 3],
    ) -> Frame {
        let stride = w * 4 + extra_stride;
        let mut data = vec![0xAAu8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = px(x, y);
                let i = (y * stride + x * 4) as usize;
                let p = match format {
                    PixelFormat::Bgrx => [b, g, r, 0],
                    PixelFormat::Rgbx => [r, g, b, 0],
                };
                data[i..i + 4].copy_from_slice(&p);
            }
        }
        Frame { width: w, height: h, stride, format, data }
    }

    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];

    fn rgb_test_image(w: u32, h: u32) -> impl Fn(u32, u32) -> [u8; 3] {
        let (dx, dy) = (band(w), band(h));
        move |x, y| {
            if x < dx {
                RED
            } else if x >= w - dx {
                BLUE
            } else if y < dy {
                GREEN
            } else {
                WHITE
            }
        }
    }

    fn expected_example() -> Vec<[u8; 3]> {
        let mut v = vec![RED; 4];
        v.extend(vec![GREEN; 8]);
        v.extend(vec![BLUE; 4]);
        v
    }

    #[test]
    fn example_layout_red_green_blue() {
        let f = make_frame(1920, 1080, 0, PixelFormat::Rgbx, rgb_test_image(1920, 1080));
        assert_eq!(segment_colours(&f, &example_layout()), expected_example());
    }

    #[test]
    fn mirrored_layout_reverses_order() {
        let f = make_frame(1920, 1080, 0, PixelFormat::Rgbx, rgb_test_image(1920, 1080));
        let layout = vec![
            entry(Edge::Right, 4, Origin::Bottom),
            entry(Edge::Top, 8, Origin::Right),
            entry(Edge::Left, 4, Origin::Top),
        ];
        let mut want = vec![BLUE; 4];
        want.extend(vec![GREEN; 8]);
        want.extend(vec![RED; 4]);
        assert_eq!(segment_colours(&f, &layout), want);
    }

    #[test]
    fn left_gradient_segment0_is_bottom() {
        // Brightness grows with y (downwards), so the bottom segment is the brightest.
        let (w, h) = (1920u32, 1080u32);
        let dx = band(w);
        let f = make_frame(w, h, 0, PixelFormat::Rgbx, move |x, y| {
            if x < dx {
                let v = (y * 255 / (h - 1)) as u8;
                [v, v, v]
            } else {
                [0, 0, 0]
            }
        });
        let got = segment_colours(&f, &[entry(Edge::Left, 4, Origin::Bottom)]);
        for i in 0..3 {
            assert!(got[i][0] > got[i + 1][0], "segment {} not brighter than {}: {:?}", i, i + 1, got);
        }
        assert!(got[0][0] > 190 && got[3][0] < 65, "{:?}", got);
        let top_first = segment_colours(&f, &[entry(Edge::Left, 4, Origin::Top)]);
        assert!(top_first[0][0] < top_first[3][0]);
    }

    #[test]
    fn bgrx_and_rgbx_agree() {
        let img = |x: u32, y: u32| [(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8];
        let a = make_frame(640, 360, 0, PixelFormat::Rgbx, img);
        let b = make_frame(640, 360, 0, PixelFormat::Bgrx, img);
        let l = example_layout();
        assert_eq!(segment_colours(&a, &l), segment_colours(&b, &l));
    }

    #[test]
    fn stride_larger_than_width_works() {
        let img = rgb_test_image(1920, 1080);
        let a = make_frame(1920, 1080, 0, PixelFormat::Bgrx, &img);
        let b = make_frame(1920, 1080, 64, PixelFormat::Bgrx, &img);
        assert_eq!(segment_colours(&b, &example_layout()), expected_example());
        assert_eq!(segment_colours(&a, &example_layout()), segment_colours(&b, &example_layout()));
    }

    #[test]
    fn only_band_pixels_matter() {
        // A capture source may fill only `band_rects`; everything else must not change colours.
        let img = |x: u32, y: u32| [(x % 251) as u8, (y % 241) as u8, ((x * 7 + y) % 239) as u8];
        for (w, h) in [(1920, 1080), (640, 360), (3, 2)] {
            let full = make_frame(w, h, 8, PixelFormat::Bgrx, img);
            for layout in [example_layout(), vec![entry(Edge::Bottom, 5, Origin::Right), entry(Edge::Left, 3, Origin::Top)]] {
                let edges: Vec<Edge> = layout.iter().map(|e| e.edge).collect();
                let rects = band_rects(w, h, &edges);
                let mut sparse = make_frame(w, h, 8, PixelFormat::Bgrx, |_, _| [77, 3, 200]);
                for r in &rects {
                    for y in (r.y0..r.y1).filter(|y| y % r.y_step == 0) {
                        let a = (y * full.stride + r.x0 * 4) as usize;
                        let b = (y * full.stride + r.x1 * 4) as usize;
                        sparse.data[a..b].copy_from_slice(&full.data[a..b]);
                    }
                }
                assert_eq!(segment_colours(&sparse, &layout), segment_colours(&full, &layout), "{w}x{h}");
            }
        }
    }

    #[test]
    fn band_rects_cover_only_used_edges() {
        let r = band_rects(1920, 1080, &[Edge::Right, Edge::Left, Edge::Top, Edge::Left]);
        let (dx, dy) = (band(1920), band(1080));
        assert_eq!(
            r,
            vec![
                Rect { x0: 0, x1: dx, y0: 0, y1: 1080, y_step: 4 },
                Rect { x0: 0, x1: 1920, y0: 0, y1: dy, y_step: 4 },
                Rect { x0: 1920 - dx, x1: 1920, y0: 0, y1: 1080, y_step: 4 },
            ]
        );
        let px: u32 = r.iter().map(|r| (r.x1 - r.x0) * (r.y1 - r.y0) / r.y_step).sum();
        assert!(px < 1920 * 1080 / 10, "copied pixels {px}");
    }

    #[test]
    fn every_segment_has_sampled_rows() {
        // Each span `segment_colours` builds must contain a row on the row_step grid.
        for h in (1..=4400).step_by(7) {
            let st = row_step(h);
            for n in 1..=16usize {
                for i in 0..n {
                    let (a, b) = span(0, h, i, n);
                    assert!(a.next_multiple_of(st) < b, "h={h} n={n} i={i} span {a}..{b} step {st}");
                }
            }
            let d = band_depth(h);
            assert!(h.saturating_sub(d).next_multiple_of(st) < h, "bottom band h={h}");
        }
    }

    #[test]
    fn tiny_frame_does_not_panic() {
        let f = make_frame(3, 2, 0, PixelFormat::Rgbx, |_, _| WHITE);
        let got = segment_colours(&f, &example_layout());
        assert_eq!(got.len(), 16);
        assert!(got.iter().all(|c| *c == WHITE));
    }

    #[test]
    fn black_input_gives_black_output() {
        let mut p = Pipeline::new(1.0, 0.5);
        assert_eq!(p.apply(&[[0, 0, 0]; 16]), vec![[0, 0, 0]; 16]);
        // dark grey below threshold also turns off
        assert_eq!(p.apply(&[[11, 9, 5]; 4]), vec![[0, 0, 0]; 4]);
    }

    #[test]
    fn brightness_max_halves_white() {
        let mut p = Pipeline::new(0.5, 0.0);
        let out = p.apply(&[WHITE]);
        for c in out[0] {
            assert!((c as i32 - 128).abs() <= 1, "{:?}", out);
        }
    }

    #[test]
    fn saturation_boost_keeps_grey_and_pushes_colour() {
        let mut p = Pipeline::new(1.0, 0.0);
        assert_eq!(p.apply(&[[100, 100, 100]]), vec![[100, 100, 100]]);
        let o = p.apply(&[[200, 100, 100]])[0];
        assert!(o[0] > 200 && o[1] < 100, "{:?}", o);
    }

    #[test]
    fn smoothing_blends_and_snaps_to_black() {
        let mut p = Pipeline::new(1.0, 0.5);
        assert_eq!(p.apply(&[WHITE]), vec![WHITE]);
        let o = p.apply(&[[0, 0, 0]])[0];
        assert!((o[0] as i32 - 128).abs() <= 1, "{:?}", o);
        let mut last = o;
        for _ in 0..20 {
            last = p.apply(&[[0, 0, 0]])[0];
        }
        assert_eq!(last, [0, 0, 0]);
    }

    #[test]
    fn timing_1080p() {
        let f = make_frame(1920, 1080, 0, PixelFormat::Bgrx, rgb_test_image(1920, 1080));
        let l = example_layout();
        let n = 200;
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(segment_colours(std::hint::black_box(&f), &l));
        }
        let us = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("segment_colours 1920x1080: {:.1} us/call (debug_assertions={})", us, cfg!(debug_assertions));
    }
}
