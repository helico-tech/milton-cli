use std::{
    env, fs,
    io::{self, Read},
};

fn main() {
    let exe = env::current_exe().unwrap();
    let mut image = Vec::new();
    io::stdin().read_to_end(&mut image).unwrap();
    assert_eq!(image, b"P5\n2 1\n255\n# ");
    let model = fs::read_to_string(exe.with_extension("model")).unwrap();
    fs::write(exe.with_extension("ran"), b"ready").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while exe.with_extension("pause").exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    eprintln!("private diagnostic");
    print!("{model}");
    if model == "private partial" {
        std::process::exit(42);
    }
}
