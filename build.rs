fn main() {
    // Cargo release builds omit this cfg by default; RUSTFLAGS can still set it.
    println!("cargo::rustc-check-cfg=cfg(qualification_build)");
    if std::env::var("PROFILE").as_deref() == Ok("debug") {
        println!("cargo::rustc-cfg=qualification_build");
    }
}
