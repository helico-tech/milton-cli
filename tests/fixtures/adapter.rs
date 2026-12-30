use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::{env, fs, process};

fn main() {
    assert_eq!(env::args_os().count(), 1);
    assert_eq!(env::current_dir().unwrap().to_str(), Some("/"));
    assert!(env::var_os("PATH").is_none());
    let mut input = io::stdin().lock();
    let executable = env::current_exe().unwrap();
    let mut mode = [b'T'];
    if env::var_os("LINGER").is_none() {
        input.read_exact(&mut mode).unwrap();
        if mode[0] == b'L' {
            // Replace this same PID, closing both output pipes before the receipt.
            let error = process::Command::new(&executable)
                .env("LINGER", "1")
                .stdout(process::Stdio::null())
                .stderr(process::Stdio::null())
                .exec();
            panic!("{error}");
        }
    }
    fs::write(executable.with_extension("pid"), process::id().to_string()).unwrap();
    match mode[0] {
        b'=' => {
            let mut rest = Vec::new();
            input.read_to_end(&mut rest).unwrap();
            assert_eq!(rest, b"\0\xff$()");
            eprintln!("private diagnostic");
            io::stdout().write_all("résumé\n".as_bytes()).unwrap();
        }
        b'!' => {
            eprintln!("private diagnostic");
            io::stdout().write_all(b"private partial result").unwrap();
            process::exit(42);
        }
        b'?' => io::stdout().write_all(b"private\xff").unwrap(),
        b'O' | b'E' => {
            let (mut pipe, limit): (Box<dyn Write>, _) = if mode[0] == b'O' {
                (Box::new(io::stdout()), 1024 * 1024)
            } else {
                (Box::new(io::stderr()), 64 * 1024)
            };
            pipe.write_all(&vec![b'a'; limit + 1]).unwrap();
            pipe.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(15));
        }
        b'B' => {
            io::stdout().write_all(&vec![b'b'; 1024 * 1024]).unwrap();
            io::stderr().write_all(&vec![b'e'; 64 * 1024]).unwrap();
            assert_eq!(
                io::copy(&mut input, &mut io::sink()).unwrap(),
                8 * 1024 * 1024 - 1
            );
        }
        b'X' => (),
        b'T' => std::thread::sleep(std::time::Duration::from_secs(15)),
        _ => unreachable!(),
    }
}
