//! Developer tool: add some files to a Windows ISO's boot.wim and write the result out.
//! `cargo run --example inject -- windows.iso out-boot.wim path/in/pe=local-file ...`
use rb_core::inject::{plan, PatchedDisc};
use rb_core::udf::Udf;
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let files: Vec<(String, Vec<u8>)> = args[2..]
        .iter()
        .map(|a| {
            let (to, from) = a.split_once('=').expect("path=file");
            (to.to_string(), std::fs::read(from).expect("reading input"))
        })
        .collect();
    let mut iso = std::fs::File::open(&args[0]).expect("iso");
    let p = plan(&mut iso, &files).expect("patch");
    let disc = PatchedDisc::new(iso, p).expect("disc");
    // Read the new boot.wim back through the patched disc's own UDF tree.
    let mut udf = Udf::open(disc).expect("patched UDF");
    let node = udf.find("/sources/boot.wim").expect("boot.wim");
    let mut out = std::fs::File::create(&args[1]).expect("out");
    let mut buf = vec![0u8; 1 << 20];
    let mut off = 0;
    while off < node.size {
        let n = udf.read(&node, off, &mut buf).expect("read");
        out.write_all(&buf[..n]).unwrap();
        off += n as u64;
    }
    println!("{} bytes", node.size);
}
