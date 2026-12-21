//! `rustyboot.cfg` — optional, lives in the root of the data partition.
//!
//! ```text
//! # global
//! timeout = 5            # auto-boot `default` after N seconds (0 = never)
//! default = arch.iso
//! accent  = #d9622b
//! debug   = true         # write rustyboot-debug.log to the EFI partition
//! loader  = auto         # auto | firmware | manual
//!
//! # per image: [file name]
//! [mystery.iso]
//! name    = My weird live CD
//! kernel  = /boot/vmlinuz
//! initrd  = /boot/initrd.img, /boot/extra.img
//! cmdline = quiet splash iso-scan/filename={iso}
//! append  = nomodeset              # tacked onto whatever we detect
//! hidden  = true
//! ```

use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, Default)]
pub struct IsoOverride {
    pub file: String,
    pub name: Option<String>,
    pub kernel: Option<String>,
    pub initrds: Vec<String>,
    pub cmdline: Option<String>,
    pub append: Option<String>,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub timeout: u32,
    pub default: Option<String>,
    pub accent: Option<u32>,
    pub scan_depth: Option<usize>,
    /// `auto` (default), `firmware` or `manual`: how the kernel is started.
    pub loader: Option<String>,
    /// Write a debug log to the EFI partition.
    pub debug: bool,
    /// Windows 11: skip the TPM / Secure Boot / RAM / CPU / storage checks in Setup.
    pub windows_bypass: bool,
    pub overrides: Vec<IsoOverride>,
}

impl Config {
    pub fn for_file(&self, name: &str) -> Option<&IsoOverride> {
        self.overrides.iter().find(|o| o.file.eq_ignore_ascii_case(name))
    }
}

pub fn parse(text: &str) -> Config {
    let mut c = Config::default();
    let mut cur: Option<IsoOverride> = None;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if let Some(o) = cur.take() {
                c.overrides.push(o);
            }
            cur = Some(IsoOverride { file: sec.trim().to_string(), ..Default::default() });
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
        match (&mut cur, k.as_str()) {
            (None, "timeout") => c.timeout = v.parse().unwrap_or(0),
            (None, "default") => c.default = Some(v),
            (None, "accent") => c.accent = parse_hex(&v),
            (None, "scan_depth") => c.scan_depth = v.parse().ok(),
            (None, "loader") => c.loader = Some(v),
            (None, "windows_bypass") => c.windows_bypass = matches!(v.as_str(), "true" | "yes" | "1" | "on"),
            (None, "debug") => c.debug = matches!(v.as_str(), "true" | "yes" | "1" | "on"),
            (Some(o), "name") => o.name = Some(v),
            (Some(o), "kernel") => o.kernel = Some(v),
            (Some(o), "initrd") => o.initrds = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            (Some(o), "cmdline") => o.cmdline = Some(v),
            (Some(o), "append") => o.append = Some(v),
            (Some(o), "hidden") => o.hidden = matches!(v.as_str(), "true" | "yes" | "1"),
            _ => {}
        }
    }
    if let Some(o) = cur {
        c.overrides.push(o);
    }
    c
}

/// Cut a trailing ` # comment`, but keep a value that merely starts with `#`
/// (`accent = #d9622b`).
fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    for i in 1..b.len() {
        if b[i] == b'#' && b[i - 1].is_ascii_whitespace() && !line[..i].trim_end().ends_with('=') {
            return &line[..i];
        }
    }
    line
}

/// Written to the root of the data partition on install. Everything is
/// commented out and shows the built-in default, so the file changes nothing
/// until a line is un-commented.
pub const DEFAULT_CONFIG: &str = "\
# RustyBoot settings
#
# Everything here is optional. Remove the leading '#' from a line to change
# that setting, save the file, and boot from the drive again.
# Lines starting with '#' are ignored.

# ---- Menu ------------------------------------------------------------------

# Boot the `default` image automatically after this many seconds (0 = wait
# for a key press). Any key cancels the countdown.
#timeout = 0

# File name of the image to preselect (and to auto-boot when timeout is set).
#default = my-distro.iso

# Accent colour of the menu, as #RRGGBB.
#accent = #e8672c

# How many folder levels below the drive's root are searched for .iso files.
#scan_depth = 6

# ---- Booting ---------------------------------------------------------------

# How kernels are started:
#   auto      try the firmware first, fall back to RustyBoot's own loader
#   firmware  only the firmware's loader
#   manual    only RustyBoot's own loader (try this if a kernel is refused)
#loader = auto

# Write rustyboot-debug.log to the small RBOOT-EFI partition on every boot.
# Useful when something won't start: send that file along with the problem.
#debug = false

# Windows 11 installs: skip Setup's TPM, Secure Boot, RAM, CPU and storage checks.
#windows_bypass = false

# ---- Per image -------------------------------------------------------------
# A section is named after the image's file name. All keys are optional.
# In kernel parameters, {iso} is the image's path on this drive, {dev} the
# drive's device, {label} its label and {volid} the image's own volume id.
#
#[my-distro.iso]
#name    = My Distro          # name shown in the menu
#hidden  = false              # true hides the image from the menu
#append  = nomodeset          # extra kernel parameters, added to the detected ones
#
# For images RustyBoot can't work out by itself, describe the boot yourself:
#kernel  = /boot/vmlinuz      # path inside the image
#initrd  = /boot/initrd.img   # several: /boot/ucode.img, /boot/initrd.img
#cmdline = quiet splash iso-scan/filename={iso}
";
fn parse_hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.trim_start_matches('#'), 16).ok()
}

/// Written to the root of the data partition next to `rustyboot/rbmount.exe`. Windows Setup runs
/// it in its first phase; `rbmount.exe` then attaches the ISO RustyBoot started as a DVD drive, so
/// Setup finds `\sources\install.wim`. An existing file with this name is never replaced.
pub const WINDOWS_AUTOUNATTEND: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- Added by RustyBoot: lets Windows Setup find the install files inside the ISO file. -->
<unattend xmlns="urn:schemas-microsoft-com:unattend">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Description>RustyBoot: attach the Windows ISO</Description>
          <Path>cmd /c for %d in (C D E F G H I J K L M N O P Q R S T U V W X Y Z) do @if exist %d:\rustyboot\rbmount.exe %d:\rustyboot\rbmount.exe</Path>
        </RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
</unattend>
"#;
