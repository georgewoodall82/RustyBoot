//! `cargo run -p rb-core --example inspect -- some.iso [/path/on/drive.iso]`
//! Shows what RustyBoot would do with an ISO.
use rb_core::io::{ReadCache, Storage};
use rb_core::iso9660::Iso;
use rb_core::recipes::{self, Ctx};

fn main() {
    let path = std::env::args().nth(1).expect("usage: inspect file.iso [iso-path-on-drive]");
    let on_drive = std::env::args().nth(2).unwrap_or_else(|| format!("/{}", std::path::Path::new(&path).file_name().unwrap().to_string_lossy()));
    let f = std::fs::File::open(&path).unwrap();
    println!("size {} bytes", f.len());
    let mut iso = Iso::open(ReadCache::new(f)).unwrap();
    let root = iso.root();
    let names: Vec<_> = iso.read_dir(&root).unwrap().into_iter().map(|e| e.name).collect();
    println!("volume id: {:?}\nroot: {:?}", iso.volume_id, names);
    let d = recipes::inspect(&mut iso, &Ctx { iso_path: &on_drive, data_label: "RustyBoot", over: None });
    println!("family {:?}  name {:?}  source {:?}\nnotes {:?}", d.family, d.name, d.source, d.notes);
    for e in &d.entries {
        println!("- {}\n    kernel {}\n    initrds {:?}\n    cmdline {}", e.title, e.kernel, e.initrds, e.cmdline);
    }
}
