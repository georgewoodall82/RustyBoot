//! Tolerant parsers for the bits of distro boot configs we care about.
//!
//! We never execute GRUB scripts; we only lift `menuentry` blocks out of
//! `loopback.cfg`/`grub.cfg` (the files distros publish precisely so ISOs can
//! be booted from a file) and read systemd-boot style `.conf` entries.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, Default)]
pub struct MenuEntry {
    pub title: String,
    pub kernel: String,
    pub args: String,
    pub initrds: Vec<String>,
}

pub fn parse_grub(text: &str) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    let mut cur: Option<MenuEntry> = None;
    let mut depth = 0i32;
    let mut opened = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(e) = cur.as_mut() else {
            if let Some(rest) = line.strip_prefix("menuentry") {
                if rest.starts_with(char::is_whitespace) {
                    cur = Some(MenuEntry { title: title_of(rest.trim_start()), ..Default::default() });
                    depth = brace_delta(line);
                    opened = depth > 0;
                }
            }
            continue;
        };
        let mut words = line.split_whitespace();
        match words.next().unwrap_or("") {
            "linux" | "linuxefi" | "linux16" if e.kernel.is_empty() => {
                e.kernel = words.next().unwrap_or("").to_string();
                e.args = words.collect::<Vec<_>>().join(" ");
            }
            "initrd" | "initrdefi" | "initrd16" if e.initrds.is_empty() => {
                e.initrds = words.map(|w| w.to_string()).collect();
            }
            _ => {}
        }
        depth += brace_delta(line);
        if depth > 0 {
            opened = true;
        }
        if opened && depth <= 0 {
            let e = cur.take().unwrap();
            if !e.kernel.is_empty() {
                out.push(e);
            }
        }
    }
    out
}

fn title_of(mut s: &str) -> String {
    // Options may come first: `menuentry --hotkey=g 'Graphical install'`.
    while s.starts_with("--") {
        let (opt, rest) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
        s = rest.trim_start();
        if matches!(opt, "--class" | "--users" | "--hotkey" | "--id") {
            s = s.split_once(char::is_whitespace).map_or("", |x| x.1.trim_start());
        }
    }
    let mut chars = s.chars();
    match chars.next() {
        Some(q @ ('"' | '\'')) => chars.take_while(|&c| c != q).collect(),
        _ => s.split_whitespace().next().unwrap_or("").to_string(),
    }
}

/// Net `{`/`}` on a line, ignoring quoted text and `${var}` expansions.
fn brace_delta(line: &str) -> i32 {
    let mut d = 0;
    let mut quote: Option<char> = None;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '$' if it.peek() == Some(&'{') => {
                for n in it.by_ref() {
                    if n == '}' {
                        break;
                    }
                }
            }
            '"' | '\'' => match quote {
                Some(q) if q == c => quote = None,
                None => quote = Some(c),
                _ => {}
            },
            '{' if quote.is_none() => d += 1,
            '}' if quote.is_none() => d -= 1,
            _ => {}
        }
    }
    d
}

/// systemd-boot / BLS entry (`/loader/entries/*.conf`).
pub fn parse_bls(text: &str) -> Option<MenuEntry> {
    let mut e = MenuEntry::default();
    for line in text.lines() {
        let line = line.trim();
        let (k, v) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let v = v.trim();
        match k {
            "title" => e.title = v.to_string(),
            "linux" => e.kernel = v.to_string(),
            "initrd" => e.initrds.push(v.to_string()),
            "options" => {
                if !e.args.is_empty() {
                    e.args.push(' ');
                }
                e.args.push_str(v);
            }
            _ => {}
        }
    }
    (!e.kernel.is_empty()).then_some(e)
}

/// Expand `$name` / `${name}`; unknown variables expand to nothing.
pub fn substitute(s: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let mut name = String::new();
        if it.peek() == Some(&'{') {
            it.next();
            for n in it.by_ref() {
                if n == '}' {
                    break;
                }
                name.push(n);
            }
        } else {
            while let Some(&n) = it.peek() {
                if n.is_ascii_alphanumeric() || n == '_' {
                    name.push(n);
                    it.next();
                } else {
                    break;
                }
            }
        }
        if let Some((_, v)) = vars.iter().find(|(k, _)| *k == name) {
            out.push_str(v);
        }
    }
    out
}

/// `(loop)/boot/vmlinuz` → `/boot/vmlinuz`.
pub fn strip_device(p: &str) -> String {
    let p = p.trim_matches(|c| c == '"' || c == '\'');
    let p = if p.starts_with('(') { p.split_once(')').map(|x| x.1).unwrap_or(p) } else { p };
    if p.starts_with('/') {
        p.to_string()
    } else {
        alloc::format!("/{p}")
    }
}
