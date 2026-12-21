//! What differs between Linux and Windows: finding drives, opening one for
//! writing, getting the needed privileges.

#[cfg(unix)]
mod linux;
#[cfg(unix)]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
