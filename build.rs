fn main() {
    // Never compile the descriptor into a release, even with debug assertions enabled.
    println!("cargo::rustc-check-cfg=cfg(qualification_build)");
    if std::env::var("PROFILE").as_deref() == Ok("debug") {
        println!("cargo::rustc-cfg=qualification_build");
    }
}
