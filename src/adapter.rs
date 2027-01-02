use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use AdapterError::*;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, kill_process_group};

/// Failure categories never carry paths, input, partial text or diagnostics.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AdapterError {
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

pub(crate) struct Limits {
    pub input: usize,
    pub stdout: usize,
    pub stderr: Option<usize>,
    pub time: Duration,
}

pub(crate) fn run_bounded(
    command: Command,
    input: &[u8],
    limits: &Limits,
) -> Result<String, AdapterError> {
    let (output, status) = run_bounded_bytes(command, input, limits, false)?;
    if !status.success() {
        return Err(UnsuccessfulExit);
    }
    String::from_utf8(output).map_err(|_| InvalidUtf8)
}

pub(crate) fn run_bounded_bytes(
    mut command: Command,
    input: &[u8],
    limits: &Limits,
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
    let result = exchange(&mut child, input, deadline, limits);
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

#[cfg(test)]
mod tests;
