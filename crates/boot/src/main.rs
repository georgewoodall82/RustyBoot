//! RustyBoot: a UEFI boot menu that boots Linux ISOs straight from files.

#![no_main]
#![no_std]

extern crate alloc;

#[macro_use]
mod dbg;
mod app;
mod disk;
mod gfx;
mod linux;
mod ui;
mod windows;

use uefi::prelude::*;
use uefi::proto::console::gop::GraphicsOutput;

/// Largest mode we'll switch to. Bigger panels still work, they just get
/// slower to redraw (the software renderer has no SIMD under UEFI).
const MAX_W: usize = 1920;
const MAX_H: usize = 1200;

#[entry]
fn main() -> Status {
    // The firmware resets the machine after 5 minutes unless told otherwise.
    let _ = boot::set_watchdog_timer(0, 0x10000, None);
    uefi::system::with_stdout(|o| {
        let _ = o.enable_cursor(false);
    });

    let Ok(handle) = boot::get_handle_for_protocol::<GraphicsOutput>() else {
        uefi::println!("RustyBoot: no graphics output available.");
        boot::stall(core::time::Duration::from_secs(5));
        return Status::UNSUPPORTED;
    };
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle).expect("graphics output");

    let cur = gop.current_mode_info().resolution();
    let best = gop
        .modes()
        .filter(|m| {
            let (w, h) = m.info().resolution();
            w <= MAX_W && h <= MAX_H && w >= 800
        })
        .max_by_key(|m| {
            let (w, h) = m.info().resolution();
            w * h
        });
    if let Some(m) = best {
        if m.info().resolution() != cur {
            let _ = gop.set_mode(&m);
        }
    }
    let (w, h) = gop.current_mode_info().resolution();

    let mut app = app::App::new(gop, w, h);
    app.run()
}
