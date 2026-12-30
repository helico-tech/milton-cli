use std::{
    os::unix::process::CommandExt,
    process::{Command, Output, Stdio},
};

pub fn run(mut cmd: Command, merged: bool) -> Output {
    // A concurrent fork can retain a parent-created reader until exec, masking EPIPE.
    // Create the pipe only in the CLI child, after fork. Model 2>&1 when merged.
    cmd.stderr(Stdio::piped());
    // SAFETY: Only async-signal-safe pipe, close and dup2 calls before exec.
    unsafe {
        cmd.pre_exec(move || {
            let (reader, writer) = rustix::pipe::pipe()?;
            drop(reader);
            rustix::stdio::dup2_stdout(&writer)?;
            if merged {
                rustix::stdio::dup2_stderr(&writer)?;
            }
            Ok(())
        });
    }
    let out = super::fixture::watched(&mut cmd, |_| {});
    if merged {
        assert!(out.stderr.is_empty(), "{cmd:?}: {out:?}");
    }
    out
}
