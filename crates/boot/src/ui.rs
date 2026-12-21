//! Drawing the boot menu.
//!
//! Design notes: flat surfaces, one accent colour, hairline borders, lots of
//! breathing room and a proper type hierarchy. No gradients, no glow.

use crate::app::{App, Image, Mode};
use crate::gfx::{alpha, rgb, Canvas, Color, Face, Fonts};
use alloc::string::{String, ToString};
use rb_core::recipes::Family;

const BG: Color = rgb(0x0D0E10);
const PANEL: Color = rgb(0x141518);
const FIELD: Color = rgb(0x0F1012);
const RAISED: Color = rgb(0x1C1E22);
const BORDER: Color = rgb(0x25282D);
const BORDER2: Color = rgb(0x363A41);
const TEXT: Color = rgb(0xECEDEF);
const TEXT2: Color = rgb(0xA4A9B1);
const TEXT3: Color = rgb(0x6D727B);
const WARN: Color = rgb(0xE5A23A);
const DANGER: Color = rgb(0xE5534B);

fn family_color(f: Family) -> Color {
    rgb(match f {
        Family::Ubuntu => 0xE95420,
        Family::Debian => 0xE0245E,
        Family::Fedora => 0x4C93D8,
        Family::Arch => 0x1793D1,
        Family::OpenSuse => 0x73BA25,
        Family::TinyCore => 0x2E9E83,
        Family::Linux => 0xD9A520,
        Family::Windows => 0x2D7FD8,
        Family::Generic => 0x8A8F98,
    })
}

pub fn fmt_size(b: u64) -> String {
    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;
    if b >= GB {
        let t = b * 10 / GB;
        alloc::format!("{}.{} GB", t / 10, t % 10)
    } else if b >= MB {
        alloc::format!("{} MB", b / MB)
    } else {
        alloc::format!("{} KB", b / 1000)
    }
}

struct Lay {
    k: f32,
}
impl Lay {
    fn s(&self, n: i32) -> i32 {
        libm::roundf(n as f32 * self.k) as i32
    }
}

struct Frame {
    m: i32,
    top: i32,
    hdr_h: i32,
    body_y: i32,
    body_h: i32,
    lx: i32,
    lw: i32,
    rx: i32,
    rw: i32,
    foot_y: i32,
}

fn frame(l: &Lay, w: i32, h: i32) -> Frame {
    let m = l.s(48).min(w / 16).max(l.s(20));
    let top = l.s(28);
    let hdr_h = l.s(48);
    let foot_h = l.s(28);
    let foot_y = h - l.s(26) - foot_h;
    let body_y = top + hdr_h + l.s(16);
    let body_h = foot_y - l.s(20) - body_y;
    let lw = (w * 42 / 100).clamp(l.s(360), l.s(620)).min(w - 2 * m - l.s(300));
    let lx = m;
    let rx = lx + lw + l.s(20);
    Frame { m, top, hdr_h, body_y, body_h, lx, lw, rx, rw: w - m - rx, foot_y }
}

const ROW_H: i32 = 60;
const ROW_GAP: i32 = 4;

/// Number of list rows that fit in the left panel.
pub fn list_rows(app: &App) -> usize {
    let l = Lay { k: app.k };
    let f = frame(&l, app.canvas.w, app.canvas.h);
    let list_h = f.body_h - l.s(16 + 40 + 12 + 10);
    (list_h / (l.s(ROW_H) + l.s(ROW_GAP))).max(1) as usize
}

pub fn draw(app: &mut App) {
    let l = Lay { k: app.k };
    let App { canvas: c, fonts, images, visible, sel, scroll, filter, mode, accent, label, countdown, scan_error, .. } = app;
    let (w, h) = (c.w, c.h);
    c.reset_clip();
    c.clear(BG);
    let fr = frame(&l, w, h);
    let acc = *accent;

    header(c, fonts, &l, &fr, acc, label, images.len(), *countdown, visible.get(*sel).map(|&i| &images[i]));

    // Left: list
    panel(c, fr.lx, fr.body_y, fr.lw, fr.body_h, &l);
    let pad = l.s(16);
    search_box(c, fonts, &l, fr.lx + pad, fr.body_y + pad, fr.lw - 2 * pad, filter, acc);
    let list_y = fr.body_y + pad + l.s(40) + l.s(12);
    let list_h = fr.body_h - (list_y - fr.body_y) - l.s(10);
    c.set_clip(fr.lx, list_y, fr.lw, list_h);
    if visible.is_empty() {
        empty_list(c, fonts, &l, fr.lx, list_y, fr.lw, list_h, !images.is_empty(), scan_error.as_deref(), acc);
    } else {
        let row_h = l.s(ROW_H);
        let step = row_h + l.s(ROW_GAP);
        let rows = (list_h / step).max(1) as usize;
        for (n, &idx) in visible.iter().enumerate().skip(*scroll).take(rows + 1) {
            let y = list_y + (n - *scroll) as i32 * step;
            row(c, fonts, &l, fr.lx + l.s(8), y, fr.lw - l.s(16) - if visible.len() > rows { l.s(8) } else { 0 }, row_h, &images[idx], n == *sel, acc);
        }
        if visible.len() > rows {
            let track_h = rows as i32 * step;
            let thumb_h = (track_h * rows as i32 / visible.len() as i32).max(l.s(28));
            let max_scroll = (visible.len() - rows).max(1) as i32;
            let ty = list_y + (track_h - thumb_h) * *scroll as i32 / max_scroll;
            c.rrect(fr.lx + fr.lw - l.s(10), ty, l.s(3), thumb_h, l.s(2), BORDER2);
        }
    }
    c.reset_clip();

    // Right: details
    panel(c, fr.rx, fr.body_y, fr.rw, fr.body_h, &l);
    match visible.get(*sel).map(|&i| &images[i]) {
        Some(img) => details(c, fonts, &l, &fr, img, acc),
        None => welcome(c, fonts, &l, &fr, acc),
    }

    footer(c, fonts, &l, &fr, mode, !visible.is_empty());

    match mode {
        Mode::Booting { title, status, pct } => booting(c, fonts, &l, title, status, *pct, acc),
        Mode::Error { title, msg } => message(c, fonts, &l, title, msg),
        Mode::Edit { buf, cur } => {
            let name = visible.get(*sel).map(|&i| images[i].display_name()).unwrap_or_default();
            editor(c, fonts, &l, &name, buf, *cur, acc)
        }
        Mode::Browse => {}
    }
}

fn panel(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, l: &Lay) {
    c.rrect(x, y, w, h, l.s(14), PANEL);
    c.rrect_border(x, y, w, h, l.s(14), 1, BORDER);
}

fn header(c: &mut Canvas, f: &mut Fonts, l: &Lay, fr: &Frame, acc: Color, label: &str, count: usize, countdown: Option<u32>, cur: Option<&Image>) {
    let tile = l.s(32);
    let ty = fr.top + (fr.hdr_h - tile) / 2;
    c.rrect(fr.m, ty, tile, tile, l.s(9), acc);
    let px = l.s(19);
    let tw = f.measure(Face::Bold, px, "R");
    c.text(f, Face::Bold, px, fr.m + (tile - tw) / 2, ty + (tile - f.line_height(Face::Bold, px)) / 2, "R", BG);
    let px = l.s(20);
    let lh = f.line_height(Face::Bold, px);
    c.text(f, Face::Bold, px, fr.m + tile + l.s(12), fr.top + (fr.hdr_h - lh) / 2, "RustyBoot", TEXT);

    let right = c.w - fr.m;
    let px = l.s(14);
    let lh = f.line_height(Face::Sans, px);
    let y = fr.top + (fr.hdr_h - lh) / 2;
    if let (Some(t), Some(img)) = (countdown, cur) {
        let s = alloc::format!("Booting {} in {}s  ·  press any key to cancel", f.fit(Face::Sans, px, &img.display_name(), l.s(300)), t.div_ceil(100));
        let w = f.measure(Face::Sans, px, &s);
        c.text(f, Face::Sans, px, right - w, y, &s, acc);
    } else {
        let s = alloc::format!("{} {}  ·  {}", count, if count == 1 { "image" } else { "images" }, label);
        let w = f.measure(Face::Sans, px, &s);
        c.text(f, Face::Sans, px, right - w, y, &s, TEXT3);
    }
}

fn search_box(c: &mut Canvas, f: &mut Fonts, l: &Lay, x: i32, y: i32, w: i32, filter: &str, acc: Color) {
    let h = l.s(40);
    c.rrect(x, y, w, h, l.s(10), FIELD);
    c.rrect_border(x, y, w, h, l.s(10), 1, if filter.is_empty() { BORDER } else { alpha(acc, 150) });
    // magnifier
    let (ix, iy) = ((x + l.s(18)) as f32, (y + h / 2) as f32 - l.s(1) as f32);
    let r = l.s(6) as f32;
    c.ring(ix, iy, r, 1.6 * l.k.max(1.0), TEXT3);
    c.capsule(ix + r * 0.75, iy + r * 0.75, ix + r * 1.6, iy + r * 1.6, 1.8 * l.k.max(1.0), TEXT3);
    let px = l.s(14);
    let ty = y + (h - f.line_height(Face::Sans, px)) / 2;
    let tx = x + l.s(38);
    if filter.is_empty() {
        c.text(f, Face::Sans, px, tx, ty, "Type to filter", TEXT3);
    } else {
        let adv = c.text_fit(f, Face::Sans, px, tx, ty, w - l.s(60), filter, TEXT);
        c.rect(tx + adv + 1, y + l.s(11), l.s(2), h - l.s(22), acc);
    }
}

fn monogram(c: &mut Canvas, f: &mut Fonts, l: &Lay, x: i32, y: i32, size: i32, fam: Family, name: &str) {
    let col = family_color(fam);
    c.rrect(x, y, size, size, size * 28 / 100, alpha(col, 38));
    c.rrect_border(x, y, size, size, size * 28 / 100, 1, alpha(col, 90));
    let letter: String = name.chars().find(|ch| ch.is_alphanumeric()).map(|ch| ch.to_uppercase().collect()).unwrap_or_else(|| "?".to_string());
    let px = size * 45 / 100;
    let tw = f.measure(Face::Bold, px, &letter);
    let lh = f.line_height(Face::Bold, px);
    c.text(f, Face::Bold, px, x + (size - tw) / 2, y + (size - lh) / 2, &letter, col);
    let _ = l;
}

fn row(c: &mut Canvas, f: &mut Fonts, l: &Lay, x: i32, y: i32, w: i32, h: i32, img: &Image, selected: bool, acc: Color) {
    if selected {
        c.rrect(x, y, w, h, l.s(10), RAISED);
        c.rrect_border(x, y, w, h, l.s(10), 1, BORDER2);
        c.rrect(x + l.s(1), y + h / 2 - l.s(11), l.s(3), l.s(22), l.s(2), acc);
    }
    let tile = l.s(38);
    let name = img.info.as_ref().map(|i| i.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| img.stem.clone());
    let fam = img.info.as_ref().map_or(img.guess, |i| i.family);
    monogram(c, f, l, x + l.s(16), y + (h - tile) / 2, tile, fam, &name);
    let tx = x + l.s(16) + tile + l.s(14);
    let avail = w - (tx - x) - l.s(14);
    let (p1, p2) = (l.s(15), l.s(12));
    let (h1, h2) = (f.line_height(Face::Bold, p1), f.line_height(Face::Sans, p2));
    let gap = l.s(3);
    let ty = y + (h - h1 - h2 - gap) / 2;
    c.text_fit(f, if selected { Face::Bold } else { Face::Sans }, p1, tx, ty, avail, &img.stem, if selected { TEXT } else { TEXT2 });
    let dir = img.path.rsplit_once('/').map(|x| x.0).filter(|d| !d.is_empty());
    let sub = match dir {
        Some(d) => alloc::format!("{}  ·  {}  ·  {}", fmt_size(img.size), fam.label(), d),
        None => alloc::format!("{}  ·  {}", fmt_size(img.size), fam.label()),
    };
    c.text_fit(f, Face::Sans, p2, tx, ty + h1 + gap, avail, &sub, TEXT3);
}

fn empty_list(c: &mut Canvas, f: &mut Fonts, l: &Lay, x: i32, y: i32, w: i32, h: i32, filtered: bool, err: Option<&str>, acc: Color) {
    let cx = x + w / 2;
    let cy = y + h / 2 - l.s(40);
    c.ring(cx as f32, cy as f32, l.s(22) as f32, 2.0 * l.k.max(1.0), BORDER2);
    c.ring(cx as f32, cy as f32, l.s(5) as f32, 2.0 * l.k.max(1.0), BORDER2);
    let (title, body) = if let Some(e) = err {
        ("Drive not found".to_string(), e.to_string())
    } else if filtered {
        ("No matches".to_string(), "Nothing on this drive matches your filter. Press Esc to clear it.".to_string())
    } else {
        ("No images yet".to_string(), "Copy .iso files onto the RustyBoot drive from any computer, then press F5 here to rescan.".to_string())
    };
    let px = l.s(17);
    let tw = f.measure(Face::Bold, px, &title);
    c.text(f, Face::Bold, px, cx - tw / 2, cy + l.s(40), &title, if err.is_some() { DANGER } else { TEXT });
    let px = l.s(13);
    let lh = f.line_height(Face::Sans, px) + l.s(3);
    for (i, line) in f.wrap(Face::Sans, px, &body, w - l.s(80)).iter().enumerate() {
        let lw = f.measure(Face::Sans, px, line);
        c.text(f, Face::Sans, px, cx - lw / 2, cy + l.s(70) + i as i32 * lh, line, TEXT3);
    }
    let _ = acc;
}

fn welcome(c: &mut Canvas, f: &mut Fonts, l: &Lay, fr: &Frame, acc: Color) {
    let x = fr.rx + l.s(36);
    let mut y = fr.body_y + l.s(40);
    let px = l.s(26);
    c.text(f, Face::Bold, px, x, y, "Drop in an ISO. Boot it.", TEXT);
    y += f.line_height(Face::Bold, px) + l.s(10);
    let px = l.s(15);
    c.text_fit(f, Face::Sans, px, x, y, fr.rw - l.s(72), "No installer, no extraction, no re-flashing.", TEXT2);
    y += l.s(52);
    let steps = [
        ("Copy", "Put .iso files anywhere on the RustyBoot drive. Folders are fine."),
        ("Boot", "Start any computer from this stick and pick an image from the list."),
        ("Swap", "Delete or replace files whenever you like. The list always reflects the drive."),
    ];
    for (i, (t, d)) in steps.iter().enumerate() {
        let n = alloc::format!("{}", i + 1);
        let d_px = l.s(30);
        c.rrect(x, y, d_px, d_px, d_px / 2, alpha(acc, 36));
        let nw = f.measure(Face::Bold, l.s(14), &n);
        c.text(f, Face::Bold, l.s(14), x + (d_px - nw) / 2, y + (d_px - f.line_height(Face::Bold, l.s(14))) / 2, &n, acc);
        c.text(f, Face::Bold, l.s(16), x + d_px + l.s(16), y - l.s(1), t, TEXT);
        let lines = f.wrap(Face::Sans, l.s(14), d, fr.rw - l.s(72) - d_px - l.s(16));
        for (j, line) in lines.iter().enumerate() {
            c.text(f, Face::Sans, l.s(14), x + d_px + l.s(16), y + l.s(22) + j as i32 * l.s(20), line, TEXT3);
        }
        y += l.s(72);
    }
}

fn label(c: &mut Canvas, f: &mut Fonts, l: &Lay, x: i32, y: i32, s: &str) {
    c.text(f, Face::Bold, l.s(11), x, y, s, TEXT3);
}

fn details(c: &mut Canvas, f: &mut Fonts, l: &Lay, fr: &Frame, img: &Image, acc: Color) {
    let x0 = fr.rx + l.s(32);
    let w = fr.rw - l.s(64);
    let mut y = fr.body_y + l.s(30);
    c.set_clip(fr.rx, fr.body_y, fr.rw, fr.body_h);

    let tile = l.s(56);
    let name = img.display_name();
    let fam = img.info.as_ref().map_or(img.guess, |i| i.family);
    monogram(c, f, l, x0, y, tile, fam, &name);
    let tx = x0 + tile + l.s(18);
    let p1 = l.s(24);
    let h1 = f.line_height(Face::Bold, p1);
    let p2 = l.s(14);
    let h2 = f.line_height(Face::Sans, p2);
    let ty = y + (tile - h1 - h2 - l.s(4)) / 2;
    c.text_fit(f, Face::Bold, p1, tx, ty, w - tile - l.s(18), &name, TEXT);
    c.text_fit(f, Face::Sans, p2, tx, ty + h1 + l.s(4), w - tile - l.s(18), fam.label(), TEXT2);
    y += tile + l.s(26);
    c.rect(x0, y, w, 1, BORDER);
    y += l.s(18);

    // Key / value rows
    let kv = |c: &mut Canvas, f: &mut Fonts, y: i32, k: &str, v: &str, mono: bool| {
        c.text(f, Face::Sans, l.s(13), x0, y + l.s(1), k, TEXT3);
        let (face, px) = if mono { (Face::Mono, l.s(13)) } else { (Face::Sans, l.s(14)) };
        c.text_fit(f, face, px, x0 + l.s(104), y, w - l.s(104), v, TEXT);
    };
    let step = l.s(27);
    kv(c, f, y, "File", &img.path, true);
    y += step;
    kv(c, f, y, "Size", &fmt_size(img.size), false);
    y += step;
    if let Some(info) = &img.info {
        if !info.volume_id.is_empty() {
            kv(c, f, y, "Volume", &info.volume_id, true);
            y += step;
        }
        if !info.source.is_empty() {
            kv(c, f, y, "Detected via", info.source, false);
            y += step;
        }
    }
    y += l.s(12);

    match &img.info {
        None => {
            c.text(f, Face::Sans, l.s(14), x0, y, "Reading image…", TEXT3);
        }
        Some(info) => {
            if info.entries.len() > 1 {
                label(c, f, l, x0, y, "BOOT ENTRY");
                let hint = "Tab";
                let hw = f.measure(Face::Mono, l.s(11), hint);
                c.text(f, Face::Mono, l.s(11), x0 + w - hw, y, hint, TEXT3);
                y += l.s(22);
                let row_h = l.s(32);
                let max_rows = 4usize;
                let first = img.chosen.saturating_sub(max_rows - 1).min(info.entries.len().saturating_sub(max_rows));
                for (i, e) in info.entries.iter().enumerate().skip(first).take(max_rows) {
                    let sel = i == img.chosen;
                    if sel {
                        c.rrect(x0 - l.s(8), y, w + l.s(16), row_h, l.s(8), alpha(acc, 28));
                    }
                    let cy = (y + row_h / 2) as f32;
                    c.ring((x0 + l.s(8)) as f32, cy, l.s(7) as f32, 1.5 * l.k.max(1.0), if sel { acc } else { BORDER2 });
                    if sel {
                        c.disc((x0 + l.s(8)) as f32, cy, l.s(3) as f32 + 0.5, acc);
                    }
                    let px = l.s(14);
                    c.text_fit(f, Face::Sans, px, x0 + l.s(26), y + (row_h - f.line_height(Face::Sans, px)) / 2, w - l.s(30), &e.title, if sel { TEXT } else { TEXT2 });
                    y += row_h + l.s(2);
                }
                y += l.s(12);
            }
            if let Some(e) = info.entries.get(img.chosen) {
                label(c, f, l, x0, y, "KERNEL COMMAND LINE");
                let hint = if img.cmd_edit.is_some() { "edited  ·  F2" } else { "F2 to edit" };
                let hw = f.measure(Face::Mono, l.s(11), hint);
                c.text(f, Face::Mono, l.s(11), x0 + w - hw, y, hint, if img.cmd_edit.is_some() { acc } else { TEXT3 });
                y += l.s(22);
                let cmd = img.cmdline();
                let px = l.s(13);
                let lh = f.line_height(Face::Mono, px) + l.s(3);
                let mut lines = f.wrap(Face::Mono, px, &cmd, w - l.s(28));
                if lines.is_empty() {
                    lines.push("(empty)".to_string());
                }
                let max_lines = 4;
                let truncated = lines.len() > max_lines;
                lines.truncate(max_lines);
                if truncated {
                    if let Some(last) = lines.last_mut() {
                        last.push('…');
                    }
                }
                let bh = lines.len() as i32 * lh + l.s(24);
                c.rrect(x0, y, w, bh, l.s(10), FIELD);
                c.rrect_border(x0, y, w, bh, l.s(10), 1, BORDER);
                for (i, line) in lines.iter().enumerate() {
                    c.text(f, Face::Mono, px, x0 + l.s(14), y + l.s(12) + i as i32 * lh, line, TEXT2);
                }
                y += bh + l.s(8);
                let k = alloc::format!("kernel  {}", e.kernel);
                c.text_fit(f, Face::Mono, l.s(11), x0, y, w, &k, TEXT3);
                y += l.s(24);
            }
            for note in &info.notes {
                let px = l.s(13);
                let lh = f.line_height(Face::Sans, px) + l.s(3);
                let lines = f.wrap(Face::Sans, px, note, w - l.s(44));
                let bh = lines.len() as i32 * lh + l.s(22);
                if y + bh > fr.body_y + fr.body_h - l.s(100) {
                    break;
                }
                c.rrect(x0, y, w, bh, l.s(10), alpha(WARN, 22));
                c.rrect_border(x0, y, w, bh, l.s(10), 1, alpha(WARN, 80));
                c.rect(x0 + l.s(16), y + l.s(12), l.s(2), l.s(7) + 2, WARN);
                c.disc((x0 + l.s(17)) as f32, (y + l.s(25)) as f32, 1.4 * l.k.max(1.0), WARN);
                for (i, line) in lines.iter().enumerate() {
                    c.text(f, Face::Sans, px, x0 + l.s(34), y + l.s(11) + i as i32 * lh, line, TEXT);
                }
                y += bh + l.s(10);
            }
        }
    }
    c.reset_clip();

    // Boot button pinned to the bottom of the panel.
    let bh = l.s(48);
    let by = fr.body_y + fr.body_h - l.s(28) - bh;
    let can = img.info.as_ref().is_some_and(|i| !i.entries.is_empty());
    let bw = l.s(190);
    if can {
        c.rrect(x0, by, bw, bh, l.s(12), acc);
    } else {
        c.rrect(x0, by, bw, bh, l.s(12), RAISED);
        c.rrect_border(x0, by, bw, bh, l.s(12), 1, BORDER);
    }
    let px = l.s(16);
    let s = if can { "Boot" } else { "Can't boot" };
    c.text(f, Face::Bold, px, x0 + l.s(22), by + (bh - f.line_height(Face::Bold, px)) / 2, s, if can { BG } else { TEXT3 });
    if can {
        let kp = l.s(12);
        let kw = f.measure(Face::Mono, kp, "Enter") + l.s(16);
        let kh = l.s(24);
        let kx = x0 + bw - l.s(14) - kw;
        c.rrect(kx, by + (bh - kh) / 2, kw, kh, l.s(7), alpha(BG, 70));
        c.text(f, Face::Mono, kp, kx + l.s(8), by + (bh - f.line_height(Face::Mono, kp)) / 2, "Enter", BG);
    }
}

fn keycap(c: &mut Canvas, f: &mut Fonts, l: &Lay, x: i32, y: i32, key: &str, label: &str) -> i32 {
    let kp = l.s(12);
    let kw = f.measure(Face::Mono, kp, key) + l.s(16);
    let kh = l.s(24);
    c.rrect(x, y, kw, kh, l.s(7), RAISED);
    c.rrect_border(x, y, kw, kh, l.s(7), 1, BORDER2);
    c.text(f, Face::Mono, kp, x + l.s(8), y + (kh - f.line_height(Face::Mono, kp)) / 2, key, TEXT2);
    let lp = l.s(13);
    let lw = c.text(f, Face::Sans, lp, x + kw + l.s(9), y + (kh - f.line_height(Face::Sans, lp)) / 2, label, TEXT3);
    kw + l.s(9) + lw + l.s(22)
}

fn footer(c: &mut Canvas, f: &mut Fonts, l: &Lay, fr: &Frame, mode: &Mode, has_items: bool) {
    let hints: &[(&str, &str)] = match mode {
        Mode::Edit { .. } => &[("Enter", "Accept"), ("Esc", "Cancel"), ("Arrows", "Move")],
        Mode::Browse if has_items => &[("↑↓", "Select"), ("Enter", "Boot"), ("Tab", "Entry"), ("F2", "Edit"), ("F5", "Rescan"), ("F10", "Restart"), ("F12", "Power off")],
        Mode::Browse => &[("F5", "Rescan"), ("F10", "Restart"), ("F12", "Power off")],
        _ => &[],
    };
    let mut x = fr.m;
    for (k, lab) in hints {
        x += keycap(c, f, l, x, fr.foot_y, k, lab);
    }
}

fn scrim(c: &mut Canvas) {
    let (w, h) = (c.w, c.h);
    c.rect(0, 0, w, h, rgb(0x000000) & 0x00FF_FFFF | 0xC4 << 24);
}

fn booting(c: &mut Canvas, f: &mut Fonts, l: &Lay, title: &str, status: &str, pct: u32, acc: Color) {
    scrim(c);
    let (w, h) = (l.s(520).min(c.w - l.s(40)), l.s(170));
    let (x, y) = ((c.w - w) / 2, (c.h - h) / 2);
    c.rrect(x, y, w, h, l.s(16), PANEL);
    c.rrect_border(x, y, w, h, l.s(16), 1, BORDER2);
    let px = l.s(13);
    c.text(f, Face::Bold, l.s(11), x + l.s(28), y + l.s(26), "BOOTING", TEXT3);
    c.text_fit(f, Face::Bold, l.s(22), x + l.s(28), y + l.s(46), w - l.s(56), title, TEXT);
    c.text(f, Face::Sans, px, x + l.s(28), y + l.s(88), status, TEXT2);
    let p = alloc::format!("{pct}%");
    let pw = f.measure(Face::Mono, px, &p);
    c.text(f, Face::Mono, px, x + w - l.s(28) - pw, y + l.s(88), &p, TEXT2);
    let (bx, by, bw, bh) = (x + l.s(28), y + h - l.s(40), w - l.s(56), l.s(6));
    c.rrect(bx, by, bw, bh, bh / 2, BORDER);
    let fill = (bw as u32 * pct.min(100) / 100) as i32;
    if fill > 0 {
        c.rrect(bx, by, fill.max(bh), bh, bh / 2, acc);
    }
}

fn message(c: &mut Canvas, f: &mut Fonts, l: &Lay, title: &str, msg: &str) {
    scrim(c);
    let w = l.s(620).min(c.w - l.s(40));
    let px = l.s(14);
    let lh = f.line_height(Face::Sans, px) + l.s(4);
    let lines = f.wrap(Face::Sans, px, msg, w - l.s(56));
    let h = l.s(130) + lines.len() as i32 * lh;
    let (x, y) = ((c.w - w) / 2, (c.h - h) / 2);
    c.rrect(x, y, w, h, l.s(16), PANEL);
    c.rrect_border(x, y, w, h, l.s(16), 1, alpha(DANGER, 120));
    c.rect(x + l.s(28), y + l.s(30), l.s(3), l.s(22), DANGER);
    c.text(f, Face::Bold, l.s(20), x + l.s(42), y + l.s(28), title, TEXT);
    for (i, line) in lines.iter().enumerate() {
        c.text(f, Face::Sans, px, x + l.s(28), y + l.s(72) + i as i32 * lh, line, TEXT2);
    }
    c.text(f, Face::Sans, l.s(12), x + l.s(28), y + h - l.s(34), "Press any key to go back", TEXT3);
}

fn editor(c: &mut Canvas, f: &mut Fonts, l: &Lay, name: &str, buf: &[char], cur: usize, acc: Color) {
    scrim(c);
    let w = l.s(820).min(c.w - l.s(40));
    let px = l.s(14);
    let lh = f.line_height(Face::Mono, px) + l.s(4);
    let inner = w - l.s(56) - l.s(24);
    // character-wrap so the caret position is exact
    let mut lines: alloc::vec::Vec<(usize, usize)> = alloc::vec::Vec::new();
    let mut start = 0;
    let mut cw = 0.0f32;
    for (i, ch) in buf.iter().enumerate() {
        let a = f.advance(Face::Mono, px, *ch);
        if cw + a > inner as f32 && i > start {
            lines.push((start, i));
            start = i;
            cw = 0.0;
        }
        cw += a;
    }
    lines.push((start, buf.len()));
    let h = l.s(190) + lines.len() as i32 * lh;
    let (x, y) = ((c.w - w) / 2, (c.h - h) / 2);
    c.rrect(x, y, w, h, l.s(16), PANEL);
    c.rrect_border(x, y, w, h, l.s(16), 1, BORDER2);
    c.text(f, Face::Bold, l.s(11), x + l.s(28), y + l.s(26), "KERNEL COMMAND LINE", TEXT3);
    c.text_fit(f, Face::Bold, l.s(20), x + l.s(28), y + l.s(46), w - l.s(56), name, TEXT);
    let by = y + l.s(88);
    let bh = lines.len() as i32 * lh + l.s(24);
    c.rrect(x + l.s(28), by, w - l.s(56), bh, l.s(10), FIELD);
    c.rrect_border(x + l.s(28), by, w - l.s(56), bh, l.s(10), 1, alpha(acc, 170));
    for (n, &(s, e)) in lines.iter().enumerate() {
        let text: String = buf[s..e].iter().collect();
        let ly = by + l.s(12) + n as i32 * lh;
        c.text(f, Face::Mono, px, x + l.s(40), ly, &text, TEXT);
        let last = n == lines.len() - 1;
        if cur >= s && (cur < e || (last && cur == e)) {
            let pre: String = buf[s..cur].iter().collect();
            let cx = x + l.s(40) + f.measure(Face::Mono, px, &pre);
            c.rect(cx, ly, l.s(2), lh - l.s(2), acc);
        }
    }
    c.text(f, Face::Sans, l.s(12), x + l.s(28), y + h - l.s(38), "Changes apply to this boot only.", TEXT3);
}
