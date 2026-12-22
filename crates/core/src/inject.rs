//! A Windows disc image with files added to its `sources/boot.wim`, without touching the ISO.
//!
//! The bigger `boot.wim` is placed past the end of the original disc, and the few UDF
//! structures that say where it lives are patched on the fly. Used to make Windows Setup run
//! RustyBoot's helper before it starts, and to hand old versions drivers they don't have.

use crate::io::{Error, Result, Storage};
use crate::udf::{Node, Udf};
use crate::wim;
use alloc::string::String;
use alloc::vec::Vec;

const SECTOR: u64 = 2048;
const BOOT_WIM: &str = "/sources/boot.wim";

struct UdfFile<'a, S: Storage> {
    udf: &'a mut Udf<S>,
    node: Node,
}

impl<S: Storage> Storage for UdfFile<'_, S> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if self.udf.read(&self.node, offset, buf)? != buf.len() {
            return Err(Error::Io);
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.node.size
    }
}

/// Where the helper goes in Windows PE, and the file that makes PE run it first.
pub const HELPER: &str = "rustyboot/rbmount.exe";
pub const WINPESHL: &str = "Windows/System32/winpeshl.ini";

/// Is this a Windows install disc?
pub fn is_setup<S: Storage>(iso: &mut S) -> bool {
    let Ok(mut udf) = Udf::open(iso) else { return false };
    udf.exists(BOOT_WIM) && ["/sources/install.wim", "/sources/install.esd", "/sources/install.swm"].iter().any(|p| udf.exists(p))
}

/// The `winpeshl.ini` to put in the boot image: our helper first, then whatever it would have
/// started anyway.
pub fn startup<S: Storage>(iso: &mut S) -> Result<Vec<u8>> {
    let mut udf = Udf::open(iso)?;
    let node = udf.find(BOOT_WIM)?;
    let mut boot = UdfFile { udf: &mut udf, node };
    let existing = wim::lookup(&mut boot, WINPESHL, true)?;
    let has_setup = wim::lookup(&mut boot, "setup.exe", false)?.is_some();
    Ok(winpeshl(existing.as_deref(), has_setup))
}

/// Without a `winpeshl.ini`, Windows PE runs `X:\setup.exe`, or `startnet.cmd` if there's none.
/// An image that already has one keeps it, with the helper added in front.
fn winpeshl(existing: Option<&[u8]>, has_setup: bool) -> Vec<u8> {
    const OURS: &str = r"%SYSTEMDRIVE%\rustyboot\rbmount.exe";
    let default = if has_setup { r"%SYSTEMDRIVE%\setup.exe" } else { r"%SYSTEMROOT%\System32\cmd.exe, /k %SYSTEMROOT%\System32\startnet.cmd" };
    let text = existing.map(|b| match b {
        [0xFF, 0xFE, rest @ ..] => char::decode_utf16(rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]))).map(|r| r.unwrap_or('?')).collect(),
        _ => String::from_utf8_lossy(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b)).into_owned(),
    });
    // `[LaunchApp]` names one program (`AppPath = ...`) and runs before the `[LaunchApps]` list.
    let mut section = String::new();
    let (mut first, mut list) = (None, Vec::new());
    for line in text.iter().flat_map(|t| t.lines()).map(str::trim) {
        if line.starts_with('[') {
            section = line.to_ascii_lowercase();
        } else if line.is_empty() || line.starts_with(';') {
        } else if section == "[launchapp]" {
            match line.split_once('=') {
                Some((k, v)) if k.trim().eq_ignore_ascii_case("apppath") => first = Some(v.trim()),
                _ => {}
            }
        } else if section == "[launchapps]" {
            list.push(line);
        }
    }
    let mut apps: Vec<&str> = first.into_iter().chain(list).collect();
    if apps.is_empty() {
        apps.push(default);
    }
    let mut out = String::from("[LaunchApps]\r\n");
    for app in core::iter::once(OURS).chain(apps) {
        out.push_str(app);
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// Everything needed to serve the patched disc.
pub struct Plan {
    wim: wim::Patch,
    node: Node,
    /// Byte offset of the new `boot.wim` on the patched disc.
    start: u64,
    /// Replacement sectors, by sector number.
    sectors: Vec<(u64, Vec<u8>)>,
}

/// Work out how to add `files` (paths from the root of the Windows PE drive) to the image.
pub fn plan<S: Storage>(iso: &mut S, files: &[(String, Vec<u8>)]) -> Result<Plan> {
    let start = iso.len().div_ceil(SECTOR) * SECTOR;
    let mut udf = Udf::open(iso)?;
    let node = udf.find(BOOT_WIM)?;
    let patch = wim::inject(&mut UdfFile { udf: &mut udf, node: node.clone() }, files)?;
    let sectors = udf.relocate(BOOT_WIM, start / SECTOR, patch.len())?;
    Ok(Plan { wim: patch, node, start, sectors })
}

pub struct PatchedDisc<S: Storage> {
    udf: Udf<S>,
    plan: Plan,
}

impl<S: Storage> PatchedDisc<S> {
    pub fn new(iso: S, plan: Plan) -> Result<Self> {
        Ok(PatchedDisc { udf: Udf::open(iso)?, plan })
    }
}

impl<S: Storage> Storage for PatchedDisc<S> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset.checked_add(buf.len() as u64).ok_or(Error::Io)? > self.len() {
            return Err(Error::Io);
        }
        let p = &self.plan;
        let original = self.udf.storage_mut().len();
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let left = buf.len() - done;
            let n = if at >= p.start {
                // Inside the new boot.wim: patched header, original body, appended tail.
                let pos = at - p.start;
                let header = wim::HEADER_LEN as u64;
                if pos < header {
                    let n = left.min((header - pos) as usize);
                    buf[done..done + n].copy_from_slice(&p.wim.header[pos as usize..pos as usize + n]);
                    n
                } else if pos < p.wim.base_len {
                    let n = (left as u64).min(p.wim.base_len - pos) as usize;
                    if self.udf.read(&p.node, pos, &mut buf[done..done + n])? != n {
                        return Err(Error::Io);
                    }
                    n
                } else if pos < p.wim.len() {
                    let o = (pos - p.wim.base_len) as usize;
                    let n = left.min(p.wim.tail.len() - o);
                    buf[done..done + n].copy_from_slice(&p.wim.tail[o..o + n]);
                    n
                } else {
                    buf[done..].fill(0);
                    left
                }
            } else {
                let sector = at / SECTOR;
                let within = (at % SECTOR) as usize;
                if let Some((_, data)) = p.sectors.iter().find(|(s, _)| *s == sector) {
                    let n = left.min(SECTOR as usize - within);
                    buf[done..done + n].copy_from_slice(&data[within..within + n]);
                    n
                } else if at >= original {
                    // The padding between the old end of the disc and the new file.
                    let n = (left as u64).min(p.start - at) as usize;
                    buf[done..done + n].fill(0);
                    n
                } else {
                    // Up to the next patched sector (or the end of the original), in one go.
                    let next = p.sectors.iter().map(|(s, _)| s * SECTOR).filter(|&b| b > at).min().unwrap_or(u64::MAX);
                    let n = (left as u64).min(next - at).min(original - at) as usize;
                    self.udf.storage_mut().read_at(at, &mut buf[done..done + n])?;
                    n
                }
            };
            done += n;
        }
        Ok(())
    }

    fn len(&self) -> u64 {
        self.plan.start + self.plan.wim.len().div_ceil(SECTOR) * SECTOR
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(existing: Option<&[u8]>, has_setup: bool) -> Vec<String> {
        String::from_utf8(winpeshl(existing, has_setup)).unwrap().lines().map(String::from).collect()
    }

    #[test]
    fn runs_the_helper_then_what_would_have_run() {
        assert_eq!(lines(None, true), ["[LaunchApps]", r"%SYSTEMDRIVE%\rustyboot\rbmount.exe", r"%SYSTEMDRIVE%\setup.exe"]);
        assert!(lines(None, false)[2].ends_with("startnet.cmd"));
    }

    #[test]
    fn keeps_an_images_own_startup() {
        let ini = b"; custom\r\n[LaunchApps]\r\nX:\\a.cmd\r\n\r\n[LaunchApp]\r\nAppPath = X:\\first.exe\r\n";
        assert_eq!(lines(Some(ini), true)[2..], [r"X:\first.exe", r"X:\a.cmd"]);
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("[LaunchApps]\r\nX:\\b.exe".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(lines(Some(&utf16), true)[2..], [r"X:\b.exe"]);
    }
}
