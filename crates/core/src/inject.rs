//! A Windows disc image with files added to its `sources/boot.wim`, without touching the ISO.
//!
//! The bigger `boot.wim` is placed past the end of the original disc, and the few UDF
//! structures that say where it lives are patched on the fly. Used to hand Windows Setup the
//! drivers it needs before it can see the stick at all.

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
