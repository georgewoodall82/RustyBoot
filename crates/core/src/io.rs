use alloc::boxed::Box;
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The underlying device failed or we read past its end.
    Io,
    /// On-disk structures are inconsistent.
    Corrupt(&'static str),
    NotFound,
    Unsupported(&'static str),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Io => f.write_str("I/O error"),
            Error::Corrupt(m) => write!(f, "corrupt data: {m}"),
            Error::NotFound => f.write_str("not found"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {}

pub type Result<T> = core::result::Result<T, Error>;

/// Random-access byte storage. Offsets are relative to the start of the thing
/// being read (a partition, a file inside a partition, ...).
pub trait Storage {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()>;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T: Storage + ?Sized> Storage for &mut T {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        (**self).len()
    }
}

impl<T: Storage + ?Sized> Storage for Box<T> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        (**self).len()
    }
}

impl Storage for &[u8] {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let end = offset.checked_add(buf.len() as u64).ok_or(Error::Io)?;
        if end > self.len() as u64 {
            return Err(Error::Io);
        }
        buf.copy_from_slice(&self[offset as usize..end as usize]);
        Ok(())
    }
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
}

#[cfg(feature = "std")]
impl Storage for std::fs::File {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(self, buf, offset).map_err(|_| Error::Io)
        }
        #[cfg(windows)]
        {
            let mut done = 0;
            while done < buf.len() {
                match std::os::windows::fs::FileExt::seek_read(self, &mut buf[done..], offset + done as u64) {
                    Ok(0) | Err(_) => return Err(Error::Io),
                    Ok(n) => done += n,
                }
            }
            Ok(())
        }
    }
    fn len(&self) -> u64 {
        self.metadata().map(|m| m.len()).unwrap_or(0)
    }
}

/// A window of another storage: bytes `[start, start+len)`.
pub struct Slice<S> {
    pub inner: S,
    pub start: u64,
    pub length: u64,
}

impl<S: Storage> Storage for Slice<S> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let end = offset.checked_add(buf.len() as u64).ok_or(Error::Io)?;
        if end > self.length {
            return Err(Error::Io);
        }
        self.inner.read_at(self.start + offset, buf)
    }
    fn len(&self) -> u64 {
        self.length
    }
}

/// Single-window read-ahead cache. Filesystem walking issues lots of tiny
/// reads; USB sticks are much happier with a few big ones.
pub struct ReadCache<S> {
    inner: S,
    window: Vec<u8>,
    win_start: u64,
    win_len: usize,
}

impl<S: Storage> ReadCache<S> {
    const WINDOW: usize = 128 * 1024;

    pub fn new(inner: S) -> Self {
        Self { inner, window: alloc::vec![0; Self::WINDOW], win_start: 0, win_len: 0 }
    }
    pub fn into_inner(self) -> S {
        self.inner
    }
}

impl<S: Storage> Storage for ReadCache<S> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        // Big reads skip the cache entirely (but still benefit from alignment
        // done by the underlying block layer).
        if buf.len() >= Self::WINDOW / 2 {
            return self.inner.read_at(offset, buf);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            if self.win_len > 0 && pos >= self.win_start && pos < self.win_start + self.win_len as u64 {
                let rel = (pos - self.win_start) as usize;
                let n = (self.win_len - rel).min(buf.len() - done);
                buf[done..done + n].copy_from_slice(&self.window[rel..rel + n]);
                done += n;
                continue;
            }
            // Refill: aligned window, clipped to the device end.
            let start = pos & !(4095);
            let avail = self.inner.len().saturating_sub(start);
            let n = (Self::WINDOW as u64).min(avail) as usize;
            if n == 0 {
                return Err(Error::Io);
            }
            self.win_len = 0;
            self.inner.read_at(start, &mut self.window[..n])?;
            self.win_start = start;
            self.win_len = n;
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

pub(crate) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub(crate) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
pub(crate) fn le64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}
