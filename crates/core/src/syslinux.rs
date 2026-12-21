//! Parser for syslinux/isolinux configs (`LABEL` / `KERNEL` / `APPEND` / `INITRD`).
//!
//! Almost every older or smaller live ISO still ships one for BIOS boot, and it
//! names the kernel, the initrd and the kernel options, so it doubles as a recipe.

use crate::grubcfg::MenuEntry;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Default)]
pub struct Parsed {
    pub entries: Vec<MenuEntry>,
    /// Files pulled in with `INCLUDE` / `CONFIG`.
    pub includes: Vec<String>,
}

fn is_boot_module(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.ends_with(".c32") || l.ends_with(".0") || l.ends_with(".bin") || l.ends_with(".img") && l.contains("lnxboot") || l.ends_with("memdisk") || l.contains("memtest")
}

pub fn parse(text: &str) -> Parsed {
    let mut out = Parsed::default();
    let mut cur: Option<MenuEntry> = None;
    let flush = |cur: &mut Option<MenuEntry>, out: &mut Parsed| {
        if let Some(e) = cur.take() {
            if !e.kernel.is_empty() && !is_boot_module(&e.kernel) {
                out.entries.push(e);
            }
        }
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (kw, rest) = line.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((line, ""));
        match kw.to_ascii_lowercase().as_str() {
            "label" => {
                flush(&mut cur, &mut out);
                cur = Some(MenuEntry { title: rest.to_string(), ..Default::default() });
            }
            "menu" => {
                let (sub, val) = rest.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((rest, ""));
                if sub.eq_ignore_ascii_case("label") {
                    if let Some(e) = cur.as_mut() {
                        e.title = val.replace('^', "").replace('_', " ");
                    }
                }
            }
            "kernel" | "linux" => {
                if let Some(e) = cur.as_mut() {
                    if e.kernel.is_empty() {
                        e.kernel = rest.split_whitespace().next().unwrap_or("").to_string();
                    }
                }
            }
            "initrd" => {
                if let Some(e) = cur.as_mut() {
                    e.initrds.extend(rest.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
                }
            }
            "append" => {
                if let Some(e) = cur.as_mut() {
                    let mut args = Vec::new();
                    for w in rest.split_whitespace() {
                        if let Some(list) = w.strip_prefix("initrd=") {
                            e.initrds.extend(list.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()));
                        } else if w != "-" {
                            args.push(w);
                        }
                    }
                    e.args = args.join(" ");
                }
            }
            "include" | "config" => out.includes.push(rest.split_whitespace().next().unwrap_or("").to_string()),
            _ => {}
        }
    }
    flush(&mut cur, &mut out);
    out
}
