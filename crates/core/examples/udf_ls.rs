//! `cargo run -p rb-core --example udf_ls -- image.iso [path]` lists a UDF directory.
use rb_core::udf::Udf;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let f = std::fs::File::open(&a[1]).unwrap();
    let mut u = Udf::open(f).expect("udf");
    println!("volume: {:?}", u.volume_id);
    let dir = u.find(a.get(2).map(String::as_str).unwrap_or("/")).expect("path");
    if !dir.is_dir {
        println!("file, {} bytes", dir.size);
        return;
    }
    for e in u.list(&dir).unwrap() {
        let n = u.open_ent(&e).unwrap();
        println!("{} {:>12}  {}", if e.is_dir { "d" } else { "-" }, n.size, e.name);
    }
}
