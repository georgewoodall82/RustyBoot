//! Tiny software renderer: anti-aliased rounded rects, strokes, capsules and
//! text. Everything draws into a `Vec<u32>` (0x00RRGGBB) which is blitted to
//! the GOP framebuffer in one go.
//!
//! The UEFI target has no SSE, so float math is soft-float. Hot paths
//! (fills, straight edges) are integer-only; floats are used for the handful
//! of corner pixels and glyph rasterisation (cached).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use fontdue::{Font, FontSettings};

/// 0xAARRGGBB
pub type Color = u32;

pub const fn rgb(c: u32) -> Color {
    0xFF00_0000 | c
}

pub const fn alpha(c: Color, a: u8) -> Color {
    (c & 0x00FF_FFFF) | ((a as u32) << 24)
}

pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub buf: Vec<u32>,
    clip: (i32, i32, i32, i32),
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w: w as i32, h: h as i32, buf: alloc::vec![0; w * h], clip: (0, 0, w as i32, h as i32) }
    }

    pub fn set_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.clip = (x.max(0), y.max(0), (x + w).min(self.w), (y + h).min(self.h));
    }

    pub fn reset_clip(&mut self) {
        self.clip = (0, 0, self.w, self.h);
    }

    pub fn clear(&mut self, c: Color) {
        let v = c & 0x00FF_FFFF;
        self.buf.fill(v);
    }

    #[inline]
    fn put(&mut self, x: i32, y: i32, c: Color, cov: u32) {
        let (x0, y0, x1, y1) = self.clip;
        if x < x0 || y < y0 || x >= x1 || y >= y1 {
            return;
        }
        let a = ((c >> 24) * cov + 127) / 255;
        if a == 0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        if a >= 255 {
            self.buf[i] = c & 0x00FF_FFFF;
            return;
        }
        let d = self.buf[i];
        let ia = 255 - a;
        let r = (((c >> 16) & 255) * a + ((d >> 16) & 255) * ia + 127) / 255;
        let g = (((c >> 8) & 255) * a + ((d >> 8) & 255) * ia + 127) / 255;
        let b = ((c & 255) * a + (d & 255) * ia + 127) / 255;
        self.buf[i] = (r << 16) | (g << 8) | b;
    }

    /// Axis-aligned rectangle, alpha-aware.
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        let (cx0, cy0, cx1, cy1) = self.clip;
        let (x0, y0, x1, y1) = (x.max(cx0), y.max(cy0), (x + w).min(cx1), (y + h).min(cy1));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if c >> 24 == 255 {
            let v = c & 0x00FF_FFFF;
            for yy in y0..y1 {
                let row = (yy * self.w) as usize;
                self.buf[row + x0 as usize..row + x1 as usize].fill(v);
            }
        } else {
            for yy in y0..y1 {
                for xx in x0..x1 {
                    self.put(xx, yy, c, 255);
                }
            }
        }
    }

    /// Filled rounded rectangle.
    pub fn rrect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: Color) {
        let r = r.clamp(0, w.min(h) / 2);
        if r == 0 {
            return self.rect(x, y, w, h, c);
        }
        self.rect(x, y + r, w, h - 2 * r, c);
        self.rect(x + r, y, w - 2 * r, r, c);
        self.rect(x + r, y + h - r, w - 2 * r, r, c);
        for j in 0..r {
            for i in 0..r {
                let cov = corner_cov(i, j, r, r);
                if cov == 0 {
                    continue;
                }
                self.put(x + i, y + j, c, cov);
                self.put(x + w - 1 - i, y + j, c, cov);
                self.put(x + i, y + h - 1 - j, c, cov);
                self.put(x + w - 1 - i, y + h - 1 - j, c, cov);
            }
        }
    }

    /// Rounded-rect outline of thickness `t`, drawn inside the given bounds.
    pub fn rrect_border(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, t: i32, c: Color) {
        let r = r.clamp(0, w.min(h) / 2);
        let t = t.max(1);
        self.rect(x + r, y, w - 2 * r, t, c);
        self.rect(x + r, y + h - t, w - 2 * r, t, c);
        self.rect(x, y + r, t, h - 2 * r, c);
        self.rect(x + w - t, y + r, t, h - 2 * r, c);
        if r == 0 {
            // square corners
            self.rect(x, y, t, t, c);
            self.rect(x + w - t, y, t, t, c);
            self.rect(x, y + h - t, t, t, c);
            self.rect(x + w - t, y + h - t, t, t, c);
            return;
        }
        for j in 0..r {
            for i in 0..r {
                let outer = corner_cov(i, j, r, r);
                let ri = r - t;
                let inner = if ri <= 0 {
                    if i >= t && j >= t { 255 } else { 0 }
                } else {
                    corner_cov(i, j, r, ri)
                };
                let cov = outer.saturating_sub(inner);
                if cov == 0 {
                    continue;
                }
                self.put(x + i, y + j, c, cov);
                self.put(x + w - 1 - i, y + j, c, cov);
                self.put(x + i, y + h - 1 - j, c, cov);
                self.put(x + w - 1 - i, y + h - 1 - j, c, cov);
            }
        }
    }

    /// Anti-aliased thick line with round caps (for icons).
    pub fn capsule(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thick: f32, c: Color) {
        let pad = thick / 2.0 + 1.0;
        let (minx, maxx) = (x0.min(x1) - pad, x0.max(x1) + pad);
        let (miny, maxy) = (y0.min(y1) - pad, y0.max(y1) + pad);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(0.0001);
        for py in miny as i32..=maxy as i32 {
            for px in minx as i32..=maxx as i32 {
                let (fx, fy) = (px as f32 + 0.5 - x0, py as f32 + 0.5 - y0);
                let t = ((fx * dx + fy * dy) / len2).clamp(0.0, 1.0);
                let (ex, ey) = (fx - t * dx, fy - t * dy);
                let d = libm::sqrtf(ex * ex + ey * ey) - thick / 2.0;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, c, (cov * 255.0) as u32);
                }
            }
        }
    }

    /// Ring (or disc when `thick >= r`).
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, thick: f32, c: Color) {
        let pad = r + 1.5;
        for py in (cy - pad) as i32..=(cy + pad) as i32 {
            for px in (cx - pad) as i32..=(cx + pad) as i32 {
                let (fx, fy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
                let d = libm::sqrtf(fx * fx + fy * fy);
                let outer = (r - d + 0.5).clamp(0.0, 1.0);
                let inner = (r - thick - d + 0.5).clamp(0.0, 1.0);
                let cov = outer - inner;
                if cov > 0.0 {
                    self.put(px, py, c, (cov * 255.0) as u32);
                }
            }
        }
    }

    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, c: Color) {
        self.ring(cx, cy, r, r + 1.0, c);
    }

    /// Draw text with its top edge at `y`. Returns the advance in pixels.
    pub fn text(&mut self, fonts: &mut Fonts, face: Face, px: i32, x: i32, y: i32, s: &str, c: Color) -> i32 {
        let asc = fonts.ascent(face, px);
        let base = y + asc;
        let mut pen = x as f32;
        for ch in s.chars() {
            let g = fonts.glyph(face, ch, px);
            let gx = libm::roundf(pen) as i32 + g.xmin;
            let gy = base - (g.ymin + g.h as i32);
            for j in 0..g.h {
                for i in 0..g.w {
                    let cov = g.bitmap[j * g.w + i] as u32;
                    if cov != 0 {
                        // Slightly boost mid coverage: light-on-dark text otherwise looks thin.
                        let cov = (cov * (510 - cov) / 255).min(255);
                        self.put(gx + i as i32, gy + j as i32, c, cov);
                    }
                }
            }
            pen += g.advance;
        }
        libm::roundf(pen - x as f32) as i32
    }

    /// Like [`text`], but truncated with an ellipsis to fit `max_w`.
    pub fn text_fit(&mut self, fonts: &mut Fonts, face: Face, px: i32, x: i32, y: i32, max_w: i32, s: &str, c: Color) -> i32 {
        let t = fonts.fit(face, px, s, max_w);
        self.text(fonts, face, px, x, y, &t, c)
    }
}

/// Coverage (0..=255) of pixel (i, j) of the top-left corner square of a
/// rounded rect with outer radius `r`, for a shape whose radius is `rad`
/// (== `r` for the outer edge, smaller for the inner edge of a border).
fn corner_cov(i: i32, j: i32, r: i32, rad: i32) -> u32 {
    let dx = r as f32 - (i as f32 + 0.5);
    let dy = r as f32 - (j as f32 + 0.5);
    let d = libm::sqrtf(dx * dx + dy * dy) - rad as f32;
    ((0.5 - d).clamp(0.0, 1.0) * 255.0) as u32
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Face {
    Sans = 0,
    Bold = 1,
    Mono = 2,
}

struct Glyph {
    w: usize,
    h: usize,
    xmin: i32,
    ymin: i32,
    advance: f32,
    bitmap: Vec<u8>,
}

pub struct Fonts {
    faces: [Font; 3],
    cache: BTreeMap<(u8, u32, u16), Glyph>,
}

impl Fonts {
    pub fn new() -> Self {
        let load = |b: &[u8]| Font::from_bytes(b, FontSettings::default()).expect("embedded font");
        Self {
            faces: [
                load(include_bytes!("../../../assets/fonts/Sans-400.ttf")),
                load(include_bytes!("../../../assets/fonts/Sans-600.ttf")),
                load(include_bytes!("../../../assets/fonts/Mono-400.ttf")),
            ],
            cache: BTreeMap::new(),
        }
    }

    fn glyph(&mut self, face: Face, ch: char, px: i32) -> &Glyph {
        let font = &self.faces[face as usize];
        let ch = if font.lookup_glyph_index(ch) == 0 && ch != ' ' { '?' } else { ch };
        self.cache.entry((face as u8, ch as u32, px as u16)).or_insert_with(|| {
            let (m, bitmap) = font.rasterize(ch, px as f32);
            Glyph { w: m.width, h: m.height, xmin: m.xmin, ymin: m.ymin, advance: m.advance_width, bitmap }
        })
    }

    pub fn advance(&mut self, face: Face, px: i32, ch: char) -> f32 {
        self.glyph(face, ch, px).advance
    }

    pub fn ascent(&self, face: Face, px: i32) -> i32 {
        let m = self.faces[face as usize].horizontal_line_metrics(px as f32);
        m.map(|m| libm::roundf(m.ascent) as i32).unwrap_or(px)
    }

    pub fn line_height(&self, face: Face, px: i32) -> i32 {
        let m = self.faces[face as usize].horizontal_line_metrics(px as f32);
        m.map(|m| libm::roundf(m.ascent - m.descent) as i32).unwrap_or(px + 4)
    }

    pub fn measure(&mut self, face: Face, px: i32, s: &str) -> i32 {
        let mut w = 0.0;
        for ch in s.chars() {
            w += self.glyph(face, ch, px).advance;
        }
        libm::roundf(w) as i32
    }

    pub fn fit(&mut self, face: Face, px: i32, s: &str, max_w: i32) -> String {
        if self.measure(face, px, s) <= max_w {
            return s.into();
        }
        let ell = self.measure(face, px, "…");
        let mut out = String::new();
        let mut w = 0.0;
        for ch in s.chars() {
            let a = self.glyph(face, ch, px).advance;
            if libm::roundf(w + a) as i32 + ell > max_w {
                break;
            }
            w += a;
            out.push(ch);
        }
        out.push('…');
        out
    }

    /// Greedy word wrap; very long tokens are hard-broken.
    pub fn wrap(&mut self, face: Face, px: i32, s: &str, max_w: i32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        for word in s.split(' ') {
            let try_line = if cur.is_empty() { word.into() } else { alloc::format!("{cur} {word}") };
            if self.measure(face, px, &try_line) <= max_w {
                cur = try_line;
                continue;
            }
            if !cur.is_empty() {
                lines.push(core::mem::take(&mut cur));
            }
            // hard-break overly long words
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if self.measure(face, px, &piece) > max_w && piece.chars().count() > 1 {
                    piece.pop();
                    lines.push(core::mem::take(&mut piece));
                    piece.push(ch);
                }
            }
            cur = piece;
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }
}
