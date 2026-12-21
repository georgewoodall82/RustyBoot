//! Headless worker. The GUI re-executes itself with `--worker` (through `pkexec` on
//! Linux, so the window never runs as root). Progress goes to stdout as
//! simple lines:  `STEP <index> <text>`, `DONE`, `ERROR <text>`.
//!
//! It is also a handy CLI:
//!   rustyboot-installer --worker install --device /dev/sdX [--label NAME] [--esp-mib 64]
//!   rustyboot-installer --worker update  --device /dev/sdX
//!   rustyboot-installer --worker install --image disk.img --size 8G     (no root needed)

use crate::install::{self, Options};
use crate::platform;
use crate::target::Target;
use std::fs::{File, OpenOptions};

fn say(line: &str) {
    println!("{line}");
}

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1u64 << 10),
        'm' | 'M' => (&s[..s.len() - 1], 1 << 20),
        'g' | 'G' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    num.parse::<u64>().ok().map(|n| n * mult)
}

pub fn run(args: &[String]) -> i32 {
    match run_inner(args) {
        Ok(()) => {
            say("DONE");
            0
        }
        Err(e) => {
            say(&format!("ERROR {e}"));
            1
        }
    }
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let mode = args.first().map(String::as_str).unwrap_or("");
    if mode == "put" {
        return put(args);
    }
    if mode != "install" && mode != "update" {
        return Err("usage: --worker install|update (--device /dev/sdX | --image FILE --size 8G)".into());
    }
    let mut opts = Options::default();
    if let Some(l) = flag(args, "--label") {
        if l.is_empty() || l.chars().count() > 11 {
            return Err("label must be 1–11 characters".into());
        }
        opts.label = l;
    }
    if let Some(v) = flag(args, "--esp-mib") {
        opts.esp_mib = v.parse().map_err(|_| "bad --esp-mib")?;
    }
    if let Some(v) = flag(args, "--reserve-mib") {
        opts.reserve_mib = v.parse().map_err(|_| "bad --reserve-mib")?;
    }

    let (target, is_drive) = if let Some(img) = flag(args, "--image") {
        let size = flag(args, "--size").and_then(|s| parse_size(&s));
        (open_image(&img, size.filter(|_| mode == "install"), true)?, false)
    } else if let Some(dev) = flag(args, "--device") {
        (platform::open_device(&dev, mode == "install")?, true)
    } else {
        return Err("need --device or --image".into());
    };

    let mut emit = |i: usize, t: &str| say(&format!("STEP {i} {t}"));
    let total = target.len();
    let r = if mode == "install" { install::install(&target, total, &opts, &mut emit) } else { install::update(&target, &mut emit) };
    r.map_err(|e| e.to_string())?;
    if is_drive {
        platform::device_written(&target);
    }
    Ok(())
}

fn open_image(path: &str, size: Option<u64>, create: bool) -> Result<Target, String> {
    let err = |e: std::io::Error| format!("{path}: {e}");
    let f = OpenOptions::new().read(true).write(true).create(create).truncate(false).open(path).map_err(err)?;
    if let Some(sz) = size {
        f.set_len(sz).map_err(err)?;
    }
    let len = f.metadata().map_err(err)?.len();
    Ok(Target::new(f, len, Vec::new()))
}

/// `--worker put --image disk.img --file local.iso [--as /isos/name.iso]`
/// Copies a file into the data partition of an installed image or device
/// without mounting anything (contiguous allocation, root/one-level dirs).
fn put(args: &[String]) -> Result<(), String> {
    use rb_core::gpt;
    use rb_core::layout::SECTOR;
    let local = flag(args, "--file").ok_or("need --file")?;
    let dest = flag(args, "--as").unwrap_or_else(|| format!("/{}", std::path::Path::new(&local).file_name().unwrap_or_default().to_string_lossy()));
    let (f, is_drive) = match (flag(args, "--image"), flag(args, "--device")) {
        (Some(img), _) => (open_image(&img, None, false)?, false),
        (None, Some(dev)) => (platform::open_device(&dev, false)?, true),
        _ => return Err("need --image or --device".into()),
    };
    let mut head = vec![0u8; 34 * SECTOR as usize];
    f.read_exact_at(&mut head, 0).map_err(|e| e.to_string())?;
    let parts = gpt::parse(&head).map_err(|e| e.to_string())?;
    let data = parts.iter().find(|p| p.name == rb_core::DATA_PART_NAME).ok_or("no RustyBoot data partition")?;
    let len = (data.last_lba - data.first_lba + 1) * SECTOR;
    let mut win = install::Window::new(&f, data.first_lba * SECTOR, len);
    let mut vol = rb_core::exfat_fmt::Volume::open(&mut win, 0).map_err(|e| e.to_string())?;
    let mut src = File::open(&local).map_err(|e| format!("{local}: {e}"))?;
    let size = src.metadata().map_err(|e| e.to_string())?.len();
    vol.put_file(&dest, &mut src, size).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    if is_drive {
        platform::device_written(&f);
    }
    say(&format!("STEP 0 copied {local} to {dest}"));
    Ok(())
}
