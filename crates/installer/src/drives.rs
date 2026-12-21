//! USB sticks to install onto. Finding them is platform specific (see `platform`).

pub use crate::platform::list;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// `sdb` / `PhysicalDrive1`
    pub name: String,
    /// `/dev/sdb` / `\\.\PhysicalDrive1`
    pub path: String,
    pub size: u64,
    pub vendor: String,
    pub model: String,
    pub removable: bool,
    pub usb: bool,
    /// Mount points (or drive letters) of this drive's partitions.
    pub mounts: Vec<String>,
    /// Hosts the running system; never offered.
    pub system: bool,
    /// Already carries a RustyBoot install.
    pub has_rustyboot: bool,
}

impl Drive {
    pub fn title(&self) -> String {
        let t = format!("{} {}", self.vendor, self.model);
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() { "Unknown drive".into() } else { t }
    }
}

pub fn fmt_size(b: u64) -> String {
    const GB: f64 = 1e9;
    if b as f64 >= GB {
        format!("{:.1} GB", b as f64 / GB)
    } else {
        format!("{} MB", b / 1_000_000)
    }
}
