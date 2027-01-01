use std::{
    env, fs,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
};

fn main() {
    let exe = env::current_exe().unwrap();
    let models = if exe.ends_with("bin/tesseract") {
        exe.parent().unwrap().parent().unwrap().join("model")
    } else {
        exe.with_file_name("english model")
    };
    let args: Vec<_> = env::args_os().skip(1).collect();
    assert_eq!(args[..3], ["stdin", "stdout", "--tessdata-dir"]);
    assert_eq!(PathBuf::from(&args[3]), models);
    assert_eq!(
        args[4..],
        ["-l", "eng", "--oem", "1", "--psm", "7", "--dpi", "300"]
    );
    assert_eq!(env::vars_os().count(), 2);
    assert_eq!(env::var("LC_ALL").unwrap(), "C");
    assert_eq!(env::var("OMP_THREAD_LIMIT").unwrap(), "1");
    assert_eq!(
        fs::metadata(".").unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(".").unwrap().count(), 0);
    fs::write("scratch", []).unwrap();
    let model = fs::read_to_string(models.join("eng.traineddata")).unwrap();
    let mut bytes = vec![0; 4];
    let mut input = io::stdin().lock();
    input.read_exact(&mut bytes).unwrap();
    if model == "partial" {
        assert_eq!(bytes, b"P5\n4");
        print!("partial");
        return;
    }
    input.read_to_end(&mut bytes).unwrap();
    if let Some(pixels) = bytes.strip_prefix(b"P5\n4096 1024\n255\n") {
        assert_eq!(pixels.len(), 4096 * 1024);
        assert!(pixels.iter().all(|&b| b == 0));
    } else {
        assert_eq!(bytes, b"P5\n2 1\n255\n# ");
    }
    match model.as_str() {
        "during model" => fs::write(models.join("eng.traineddata"), "other").unwrap(),
        "during engine" => {
            fs::rename(&exe, exe.with_extension("old")).unwrap();
            fs::write(exe, "other").unwrap();
        }
        _ => assert_eq!(model, "privatetoken"),
    }
    print!("{model}");
}
