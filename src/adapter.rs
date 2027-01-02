use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use AdapterError::*;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, kill_process_group};

/// Failure categories never carry paths, input, partial text or diagnostics.
#[derive(Debug, PartialEq, Eq)]
pub enum AdapterError {
    AbsolutePathRequired,
    InputLimit,
    StdoutLimit,
    StderrLimit,
    Invocation,
    UnsuccessfulExit,
    InvalidUtf8,
    InputClosed,
    Timeout,
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "text adapter failed: {self:?}")
    }
}

impl std::error::Error for AdapterError {}

/// Run one caller-trusted offline executable by absolute path, without arguments
/// or inherited environment, from `/`. Send at most 8 MiB on stdin. Return only
/// successful UTF-8 stdout (at most 1 MiB); discard up to 64 KiB of stderr.
/// The result is untrusted data. A successful write proves delivery to the pipe,
/// not that the adapter consumed or recognised every byte.
///
/// This is not a sandbox. Require a stable local native executable that runs as
/// one direct child, never spawns descendants and needs no network or archive.
/// The five-second deadline covers pipe exchange and exit, not a hard bound on
/// OS scheduling, spawn or mandatory kill and reap. Only the child is managed.
pub fn run_text_adapter(executable: &Path, input: &[u8]) -> Result<String, AdapterError> {
    Profile::Synthetic.run_with_delivery(executable, input, &mut false)
}

#[derive(Clone, Copy)]
pub(crate) enum Profile<'a> {
    Synthetic,
    Tesseract(&'a Path),
}

const BEFORE_DIR: [&str; 3] = ["stdin", "stdout", "--tessdata-dir"];
const AFTER_DIR: [&str; 8] = ["-l", "eng", "--oem", "1", "--psm", "7", "--dpi", "300"];
const ENV: [(&str, &str); 2] = [("LC_ALL", "C"), ("OMP_THREAD_LIMIT", "1")];
const MODEL: &str = "eng.traineddata";

pub(crate) struct Limits {
    pub input: usize,
    pub stdout: usize,
    pub stderr: Option<usize>,
    pub time: Duration,
}

const ADAPTER_LIMITS: Limits = Limits {
    input: 8 * 1024 * 1024,
    stdout: 1024 * 1024,
    stderr: Some(64 * 1024),
    time: Duration::from_secs(5),
};

impl Profile<'_> {
    pub(crate) fn model(self, executable: &Path) -> PathBuf {
        match self {
            Self::Synthetic => executable.with_extension("model"),
            Self::Tesseract(dir) => dir.join(MODEL),
        }
    }

    pub(crate) fn digest(self, engine: Option<[u8; 32]>) -> Option<[u8; 32]> {
        if matches!(self, Self::Synthetic) {
            return engine;
        }
        // NUL-terminated fields. Paths are installation slots, not revisions.
        let mut hash = Sha256::new();
        hash.update(b"p5-stdin-utf8-v1\0tesseract-5\0private-cwd\0env-clear\0");
        for (key, value) in ENV {
            hash.update(format!("{key}={value}\0"));
        }
        for field in ["<engine>"]
            .into_iter()
            .chain(BEFORE_DIR)
            .chain(["<model-dir>"])
            .chain(AFTER_DIR)
            .chain([MODEL])
        {
            hash.update(field);
            hash.update([0]);
        }
        Some(hash.finalize().into())
    }

    pub(crate) fn run_with_delivery(
        self,
        executable: &Path,
        input: &[u8],
        delivered: &mut bool,
    ) -> Result<String, AdapterError> {
        *delivered = false;
        if !executable.is_absolute() {
            return Err(AbsolutePathRequired);
        }
        if input.len() > ADAPTER_LIMITS.input {
            return Err(InputLimit);
        }
        let mut command = Command::new(executable);
        command.env_clear().current_dir("/");
        let scratch;
        if let Self::Tesseract(dir) = self {
            scratch = tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")
                .map_err(|_| Invocation)?;
            command
                .args(BEFORE_DIR)
                .arg(dir)
                .args(AFTER_DIR)
                .envs(ENV)
                .current_dir(scratch.path());
        }
        run_bounded(command, input, &ADAPTER_LIMITS, delivered)
    }
}

pub(crate) fn run_bounded(
    command: Command,
    input: &[u8],
    limits: &Limits,
    delivered: &mut bool,
) -> Result<String, AdapterError> {
    let (output, status) = run_bounded_bytes(command, input, limits, delivered, false)?;
    if !status.success() {
        return Err(UnsuccessfulExit);
    }
    String::from_utf8(output).map_err(|_| InvalidUtf8)
}

pub(crate) fn run_bounded_bytes(
    mut command: Command,
    input: &[u8],
    limits: &Limits,
    delivered: &mut bool,
    process_group: bool,
) -> Result<(Vec<u8>, ExitStatus), AdapterError> {
    if input.len() > limits.input {
        return Err(InputLimit);
    }
    let deadline = Instant::now() + limits.time;
    if process_group {
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if limits.stderr.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .map_err(|_| Invocation)?;
    let result = exchange(&mut child, input, deadline, limits, delivered);
    if result.is_err() {
        if process_group {
            let pid = Pid::from_child(&child);
            let _ = kill_process_group(pid, Signal::KILL);
        }
        let _ = child.kill();
        child.wait().map_err(|_| Invocation)?;
    }
    result
}

fn nonblocking(pipe: &impl AsFd) -> Result<(), AdapterError> {
    let flags = fcntl_getfl(pipe).map_err(|_| Invocation)?;
    fcntl_setfl(pipe, flags | OFlags::NONBLOCK).map_err(|_| Invocation)
}

fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

// None means not ready; only a zero-byte read means EOF.
fn read_pipe(pipe: &mut impl Read, buffer: &mut [u8]) -> Result<Option<usize>, AdapterError> {
    match pipe.read(buffer) {
        Ok(n) => Ok(Some(n)),
        Err(e) if retry(&e) => Ok(None),
        Err(_) => Err(Invocation),
    }
}

fn exchange(
    child: &mut Child,
    mut input: &[u8],
    deadline: Instant,
    limits: &Limits,
    delivered: &mut bool,
) -> Result<(Vec<u8>, ExitStatus), AdapterError> {
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().zip(limits.stderr);
    nonblocking(stdin.as_ref().unwrap())?;
    nonblocking(&stdout)?;
    if let Some((pipe, _)) = &stderr {
        nonblocking(pipe)?;
    }
    // Growing step by step leaves large freed blocks behind when called repeatedly on macOS.
    let mut output = Vec::with_capacity(limits.stdout);
    let mut buffer = [0; 16384];
    let initial_wait = if limits.stderr.is_none() { 50 } else { 1000 };
    let mut idle_us = initial_wait;
    // Give each pipe one turn per deadline check, including while stdin stalls.
    while Instant::now() < deadline {
        let mut progress = false;
        if input.is_empty() {
            stdin.take();
        } else {
            match stdin.as_mut().unwrap().write(input) {
                Ok(0) => return Err(InputClosed),
                Ok(n) => {
                    input = &input[n..];
                    *delivered = input.is_empty();
                    progress = true;
                }
                Err(e) if retry(&e) => (),
                Err(_) => return Err(InputClosed),
            }
        }
        let out = read_pipe(&mut stdout, &mut buffer)?;
        if let Some(n) = out {
            if output.len() + n > limits.stdout {
                return Err(StdoutLimit);
            }
            output.extend_from_slice(&buffer[..n]);
            progress |= n > 0;
        }
        let err = if let Some((pipe, remaining)) = &mut stderr {
            let err = read_pipe(pipe, &mut buffer)?;
            if let Some(n) = err {
                *remaining = remaining.checked_sub(n).ok_or(StderrLimit)?;
                progress |= n > 0;
            }
            err
        } else {
            Some(0)
        };
        if stdin.is_none()
            && out == Some(0)
            && err == Some(0)
            && let Some(status) = child.try_wait().map_err(|_| Invocation)?
        {
            return Ok((output, status));
        }
        if progress {
            idle_us = initial_wait;
        } else {
            std::thread::sleep(Duration::from_micros(idle_us));
            idle_us = (idle_us * 2).min(1000);
        }
    }
    Err(Timeout)
}
