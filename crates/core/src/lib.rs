//! Shared logic for RustyBoot.
//!
//! Everything in here is `no_std` + `alloc` so the exact same code runs inside
//! the UEFI boot menu (which has to read exFAT and ISO9660 on its own) and in
//! the installer (which formats and verifies the stick).

#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::too_many_arguments)]

extern crate alloc;

pub mod config;
pub mod exfat;
#[cfg(feature = "std")]
pub mod exfat_fmt;
pub mod gpt;
pub mod grubcfg;
pub mod hook;
pub mod inject;
pub mod io;
pub mod iso9660;
pub mod layout;
pub mod recipes;
pub mod syslinux;
pub mod udf;
pub mod wim;

pub use io::{Error, Result, Storage};

/// Volume label of the data partition (the one you drag ISOs onto).
pub const DATA_LABEL: &str = "RustyBoot";
/// Volume label of the small FAT32 boot partition.
pub const ESP_LABEL: &str = "RBOOT-EFI";
/// GPT partition names.
pub const DATA_PART_NAME: &str = "RustyBoot data";
pub const ESP_PART_NAME: &str = "RustyBoot EFI";
/// Where the loader lives on the boot partition.
pub const EFI_DIR: &str = "EFI/RUSTYBOOT";
pub const EFI_FALLBACK: &str = "EFI/BOOT/BOOTX64.EFI";
