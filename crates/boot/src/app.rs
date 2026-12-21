//! Application state, input handling and the main loop.

use crate::disk::{self, Vol};
use crate::gfx::{Canvas, Color, Fonts};
use crate::{linux, ui};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use rb_core::config::{self, Config};
use rb_core::exfat::DirEntry;
use rb_core::io::{ReadCache, Storage};
use rb_core::iso9660::Iso;
use rb_core::recipes::{self, Ctx, Detected, Family};
use rb_core::DATA_LABEL;
use uefi::boot;
use uefi::proto::console::gop::{BltOp, BltPixel, BltRegion, GraphicsOutput};
use uefi::proto::console::text::{Key, ScanCode};
use uefi::runtime::{self, ResetType};
use uefi::{system, Status};

pub const DEFAULT_ACCENT: Color = crate::gfx::rgb(0xE8672C);

pub struct Image {
    pub path: String,
    pub name: String,
    pub stem: String,
    pub size: u64,
    pub entry: DirEntry,
    pub guess: Family,
    pub info: Option<Detected>,
    pub chosen: usize,
    /// Command line edited by the user (F2) for the chosen entry.
    pub cmd_edit: Option<String>,
}

impl Image {
    pub fn entry_cmdline(&self) -> Option<&str> {
        let info = self.info.as_ref()?;
        info.entries.get(self.chosen).map(|e| e.cmdline.as_str())
    }
    pub fn cmdline(&self) -> String {
        self.cmd_edit.clone().or_else(|| self.entry_cmdline().map(|s| s.to_string())).unwrap_or_default()
    }
    pub fn display_name(&self) -> String {
        self.info.as_ref().map(|i| i.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| self.stem.clone())
    }
}

pub enum Mode {
    Browse,
    Edit { buf: Vec<char>, cur: usize },
    Booting { title: String, status: String, pct: u32 },
    Error { title: String, msg: String },
}

pub struct App {
    pub gop: boot::ScopedProtocol<GraphicsOutput>,
    pub canvas: Canvas,
    pub fonts: Fonts,
    pub k: f32,
    pub accent: Color,

    pub vol: Option<Vol>,
    pub label: String,
    pub cfg: Config,
    pub images: Vec<Image>,
    pub filter: String,
    pub visible: Vec<usize>,
    pub sel: usize,
    pub scroll: usize,
    pub mode: Mode,
    pub scan_error: Option<String>,

    dirty: bool,
    needs_inspect: bool,
    /// Auto-boot countdown in 10 ms ticks.
    pub countdown: Option<u32>,
}

impl App {
    pub fn new(gop: boot::ScopedProtocol<GraphicsOutput>, w: usize, h: usize) -> Self {
        let k = (h as f32 / 900.0).clamp(0.8, 2.6);
        let mut app = App {
            gop,
            canvas: Canvas::new(w, h),
            fonts: Fonts::new(),
            k,
            accent: DEFAULT_ACCENT,
            vol: None,
            label: DATA_LABEL.to_string(),
            cfg: Config::default(),
            images: Vec::new(),
            filter: String::new(),
            visible: Vec::new(),
            sel: 0,
            scroll: 0,
            mode: Mode::Browse,
            scan_error: None,
            dirty: true,
            needs_inspect: false,
            countdown: None,
        };
        app.mode = Mode::Booting { title: "RustyBoot".to_string(), status: "Looking for images".to_string(), pct: 0 };
        app.redraw();
        app.mode = Mode::Browse;
        app.load();
        app
    }

    pub fn redraw(&mut self) {
        ui::draw(self);
        let (w, h) = (self.canvas.w as usize, self.canvas.h as usize);
        // BltPixel is {b, g, r, reserved}: identical to our 0x00RRGGBB little-endian u32.
        let px: &[BltPixel] = unsafe { core::slice::from_raw_parts(self.canvas.buf.as_ptr().cast(), self.canvas.buf.len()) };
        let _ = self.gop.blt(BltOp::BufferToVideo { buffer: px, src: BltRegion::Full, dest: (0, 0), dims: (w, h) });
    }

    /// (Re)open the data volume, read the config and scan for images.
    pub fn load(&mut self) {
        self.images.clear();
        self.scan_error = None;
        if self.vol.is_none() {
            self.vol = disk::find_data_volume();
        }
        let Some(vol) = self.vol.as_mut() else {
            self.scan_error = Some("Couldn't find the RustyBoot data partition on this drive.".to_string());
            self.refilter();
            return;
        };
        self.label = if vol.label.is_empty() { DATA_LABEL.to_string() } else { vol.label.clone() };
        self.cfg = vol
            .find("/rustyboot.cfg")
            .ok()
            .and_then(|e| {
                if e.size > 256 * 1024 {
                    return None;
                }
                let mut f = vol.open_file(&e).ok()?;
                let mut b = alloc::vec![0u8; e.size as usize];
                f.read_at(0, &mut b).ok()?;
                Some(config::parse(&String::from_utf8_lossy(&b)))
            })
            .unwrap_or_default();
        if self.cfg.debug {
            crate::dbg::enable();
            dlog!("config: timeout={} default={:?} scan_depth={:?} loader={:?}", self.cfg.timeout, self.cfg.default, self.cfg.scan_depth, self.cfg.loader);
            dlog!("data volume: label={:?}", vol.label);
        }
        if let Some(a) = self.cfg.accent {
            self.accent = 0xFF00_0000 | a;
        }
        let depth = self.cfg.scan_depth.unwrap_or(6);
        match vol.scan(&["iso"], depth) {
            Ok(files) => {
                for f in files {
                    let name = f.entry.name.clone();
                    if self.cfg.for_file(&name).is_some_and(|o| o.hidden) {
                        continue;
                    }
                    let stem = name.rsplit_once('.').map(|x| x.0.to_string()).unwrap_or_else(|| name.clone());
                    self.images.push(Image {
                        guess: recipes::guess_family(&name),
                        path: f.path,
                        name,
                        stem,
                        size: f.entry.size,
                        entry: f.entry,
                        info: None,
                        chosen: 0,
                        cmd_edit: None,
                    });
                }
            }
            Err(e) => self.scan_error = Some(alloc::format!("Couldn't read the data partition: {e}")),
        }
        self.refilter();
        // Preselect and arm auto-boot.
        if let Some(def) = self.cfg.default.clone() {
            if let Some(pos) = self.visible.iter().position(|&i| self.images[i].name.eq_ignore_ascii_case(&def)) {
                self.sel = pos;
                if self.cfg.timeout > 0 {
                    self.countdown = Some(self.cfg.timeout * 100);
                }
            }
        }
        self.clamp_scroll();
        self.needs_inspect = true;
    }

    fn refilter(&mut self) {
        let q = self.filter.to_ascii_lowercase();
        self.visible = (0..self.images.len()).filter(|&i| q.is_empty() || self.images[i].path.to_ascii_lowercase().contains(&q)).collect();
        self.sel = self.sel.min(self.visible.len().saturating_sub(1));
        self.scroll = 0;
        self.clamp_scroll();
        self.needs_inspect = true;
    }

    pub fn current_index(&self) -> Option<usize> {
        self.visible.get(self.sel).copied()
    }

    pub fn rows_visible(&self) -> usize {
        ui::list_rows(self)
    }

    fn clamp_scroll(&mut self) {
        let rows = self.rows_visible().max(1);
        if self.sel < self.scroll {
            self.scroll = self.sel;
        }
        if self.sel >= self.scroll + rows {
            self.scroll = self.sel + 1 - rows;
        }
        self.scroll = self.scroll.min(self.visible.len().saturating_sub(rows));
    }

    fn inspect_current(&mut self) {
        let Some(idx) = self.current_index() else { return };
        if self.images[idx].info.is_some() {
            return;
        }
        let Some(vol) = self.vol.as_mut() else { return };
        let img = &self.images[idx];
        let over = self.cfg.for_file(&img.name);
        let ctx = Ctx { iso_path: &img.path, data_label: &self.label, over };
        let detected = match vol.open_file(&img.entry).map_err(|e| e.to_string()).and_then(|f| Iso::open(ReadCache::new(f)).map_err(|e| e.to_string())) {
            Ok(mut iso) => recipes::inspect(&mut iso, &ctx),
            Err(e) => Detected {
                family: img.guess,
                name: img.stem.clone(),
                volume_id: String::new(),
                entries: Vec::new(),
                notes: alloc::vec![alloc::format!("Can't read this image ({e}). Only ISO9660 images are supported for now.")],
                source: "",
            },
        };
        self.images[idx].info = Some(detected);
    }

    fn move_sel(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let n = self.visible.len() as isize;
        self.sel = (self.sel as isize + delta).clamp(0, n - 1) as usize;
        self.clamp_scroll();
        self.needs_inspect = true;
    }

    fn cycle_entry(&mut self, dir: isize) {
        let Some(idx) = self.current_index() else { return };
        let img = &mut self.images[idx];
        let n = img.info.as_ref().map_or(0, |i| i.entries.len());
        if n > 1 {
            img.chosen = ((img.chosen as isize + dir).rem_euclid(n as isize)) as usize;
            img.cmd_edit = None;
        }
    }

    fn boot_current(&mut self) {
        let Some(idx) = self.current_index() else { return };
        self.inspect_current();
        let img = &self.images[idx];
        let Some(info) = img.info.as_ref() else { return };
        let Some(entry) = info.entries.get(img.chosen).cloned() else {
            self.mode = Mode::Error {
                title: "Can't boot this image".to_string(),
                msg: info.notes.first().cloned().unwrap_or_else(|| "No boot entry was found.".to_string()),
            };
            return;
        };
        let title = img.display_name();
        let cmdline = img.cmdline();
        let iso_path = img.path.clone();
        let windows_bypass = self.cfg.windows_bypass;
        let dir_entry = img.entry.clone();
        self.mode = Mode::Booting { title: title.clone(), status: "Preparing".to_string(), pct: 0 };
        self.redraw();
        linux::set_loader(self.cfg.loader.as_deref());
        dlog!("booting {} entry {:?}: kernel={} initrds={:?}", title, entry.title, entry.kernel, entry.initrds);
        dlog!("cmdline: {cmdline}");
        let Some(mut vol) = self.vol.take() else { return };
        use rb_core::recipes::BootMethod;
        let loader = match entry.method {
            BootMethod::LinuxEfiStub => None,
            BootMethod::WindowsBootmgr => Some("Windows boot manager"),
            BootMethod::DiscLoader => Some("image's boot loader"),
        };
        let mut last = u32::MAX;
        let err = {
            let mut progress = |status: &str, pct: u32| {
                if pct != last {
                    last = pct;
                    self.mode = Mode::Booting { title: title.clone(), status: status.to_string(), pct };
                    self.redraw();
                }
            };
            if let Some(what) = loader {
                // The virtual file system keeps using the volume, so it is handed over for good.
                let e = crate::windows::boot(vol, &dir_entry, &iso_path, windows_bypass, what, &mut progress);
                (None, e)
            } else {
                let e = linux::boot(&mut vol, &dir_entry, &entry, &cmdline, &mut progress);
                (Some(vol), e)
            }
        };
        let (vol, err) = err;
        self.vol = vol.or_else(disk::find_data_volume);
        let mut err = err;
        if crate::dbg::on() {
            dlog!("BOOT FAILED: {err}");
            match crate::dbg::flush() {
                Ok(()) => err.push_str(" (Debug log saved to the EFI partition, RBOOT-EFI, as rustyboot-debug.log.)"),
                Err(e) => err.push_str(&alloc::format!(" (Could not save the debug log: {e})")),
            }
        }
        self.mode = Mode::Error { title: "Boot failed".to_string(), msg: err };
    }

    fn wait_key(&mut self) -> Option<Key> {
        for _ in 0..1 {
            if let Ok(Some(k)) = system::with_stdin(|i| i.read_key()) {
                return Some(k);
            }
        }
        None
    }

    pub fn run(&mut self) -> ! {
        let mut tick = 0u32;
        loop {
            if self.dirty {
                self.redraw();
                self.dirty = false;
            }
            if self.needs_inspect {
                self.needs_inspect = false;
                if matches!(self.mode, Mode::Browse) && self.current_index().is_some_and(|i| self.images[i].info.is_none()) {
                    self.inspect_current();
                    self.dirty = true;
                    continue;
                }
            }
            if let Some(key) = self.wait_key() {
                self.countdown = None;
                self.on_key(key);
                self.dirty = true;
                continue;
            }
            boot::stall(core::time::Duration::from_millis(10));
            tick = tick.wrapping_add(1);
            if let Some(c) = self.countdown {
                if c == 0 {
                    self.countdown = None;
                    self.boot_current();
                    self.dirty = true;
                } else {
                    self.countdown = Some(c - 1);
                    if c % 100 == 0 {
                        self.dirty = true;
                    }
                }
            }
            let _ = tick;
        }
    }

    fn on_key(&mut self, key: Key) {
        match &mut self.mode {
            Mode::Booting { .. } => {}
            Mode::Error { .. } => self.mode = Mode::Browse,
            Mode::Edit { buf, cur } => match key {
                Key::Printable(c) => match u16::from(c) {
                    0x0D => {
                        let text: String = buf.iter().collect();
                        let text = text.trim().to_string();
                        self.mode = Mode::Browse;
                        if let Some(i) = self.current_index() {
                            self.images[i].cmd_edit = Some(text);
                        }
                    }
                    0x08 => {
                        if *cur > 0 {
                            *cur -= 1;
                            buf.remove(*cur);
                        }
                    }
                    u if u >= 0x20 => {
                        buf.insert(*cur, char::from(c));
                        *cur += 1;
                    }
                    _ => {}
                },
                Key::Special(ScanCode::ESCAPE) => self.mode = Mode::Browse,
                Key::Special(ScanCode::LEFT) => *cur = cur.saturating_sub(1),
                Key::Special(ScanCode::RIGHT) => *cur = (*cur + 1).min(buf.len()),
                Key::Special(ScanCode::HOME) => *cur = 0,
                Key::Special(ScanCode::END) => *cur = buf.len(),
                Key::Special(ScanCode::DELETE) => {
                    if *cur < buf.len() {
                        buf.remove(*cur);
                    }
                }
                _ => {}
            },
            Mode::Browse => match key {
                Key::Printable(c) => match u16::from(c) {
                    0x0D => self.boot_current(),
                    0x09 => self.cycle_entry(1),
                    0x08 => {
                        self.filter.pop();
                        self.refilter();
                    }
                    u if u >= 0x20 => {
                        self.filter.push(char::from(c));
                        self.refilter();
                    }
                    _ => {}
                },
                Key::Special(s) => match s {
                    ScanCode::UP => self.move_sel(-1),
                    ScanCode::DOWN => self.move_sel(1),
                    ScanCode::PAGE_UP => self.move_sel(-(self.rows_visible() as isize)),
                    ScanCode::PAGE_DOWN => self.move_sel(self.rows_visible() as isize),
                    ScanCode::HOME => self.move_sel(-(self.visible.len() as isize)),
                    ScanCode::END => self.move_sel(self.visible.len() as isize),
                    ScanCode::LEFT => self.cycle_entry(-1),
                    ScanCode::RIGHT => self.cycle_entry(1),
                    ScanCode::ESCAPE => {
                        if !self.filter.is_empty() {
                            self.filter.clear();
                            self.refilter();
                        }
                    }
                    ScanCode::FUNCTION_2 => {
                        if let Some(i) = self.current_index() {
                            self.inspect_current();
                            let text = self.images[i].cmdline();
                            let buf: Vec<char> = text.chars().collect();
                            self.mode = Mode::Edit { cur: buf.len(), buf };
                        }
                    }
                    ScanCode::FUNCTION_5 => self.load(),
                    ScanCode::FUNCTION_10 => runtime::reset(ResetType::COLD, Status::SUCCESS, None),
                    ScanCode::FUNCTION_12 => runtime::reset(ResetType::SHUTDOWN, Status::SUCCESS, None),
                    _ => {}
                },
            },
        }
    }
}
