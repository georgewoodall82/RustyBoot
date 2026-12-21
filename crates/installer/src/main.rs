// No console window on Windows; `platform::init_console` borrows the caller's for CLI use.
#![windows_subsystem = "windows"]

mod drives;
mod gui;
mod install;
mod platform;
mod target;
mod worker;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        platform::init_console();
    }
    match args.get(1).map(String::as_str) {
        Some("--worker") => std::process::exit(worker::run(&args[2..])),
        Some("--list") => {
            for d in drives::list(true) {
                println!("{:<10} {:>10}  {:<28} {}{}{}", d.path, drives::fmt_size(d.size), d.title(), if d.usb { "usb " } else { "" }, if d.system { "SYSTEM " } else { "" }, if d.has_rustyboot { "rustyboot" } else { "" });
            }
        }
        Some("--version") | Some("-V") => println!("rustyboot-installer {}", env!("CARGO_PKG_VERSION")),
        Some("--help") | Some("-h") => println!(
            "RustyBoot installer\n\n  rustyboot-installer                       open the installer window\n  rustyboot-installer --list                list drives it can see\n  rustyboot-installer --worker install --device DRIVE\n  rustyboot-installer --worker update  --device DRIVE\n  rustyboot-installer --worker install --image disk.img --size 8G\n  rustyboot-installer --worker put --image disk.img --file some.iso [--as /isos/some.iso]\n\nDRIVE is /dev/sdX on Linux, \\\\.\\PhysicalDriveN on Windows (see --list)."
        ),
        _ => {
            if let Err(e) = gui::run() {
                eprintln!("rustyboot-installer: {e}");
                std::process::exit(1);
            }
        }
    }
}
