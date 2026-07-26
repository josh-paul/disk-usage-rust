fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "/".to_string());
    for i in 0..5 {
        let s = rustix::fs::statvfs(path.as_str()).expect("statvfs");
        println!(
            "call {i}: f_files {:>12}  f_ffree {:>12}  used {:>9}",
            s.f_files,
            s.f_ffree,
            s.f_files - s.f_ffree
        );
    }
}
