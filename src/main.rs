use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use milton::Workspace;

mod reply_cli;
mod work_cli;
use work_cli::Work;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Print machine-readable results to stdout.
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Capture a JSON integrity baseline for a quiescent synthetic archive.
    Baseline {
        workspace: PathBuf,
        #[arg(long, value_name = "TRUSTED_EXTERNAL_FILE")]
        binding: PathBuf,
    },
    /// Compare a protected baseline with a verified synthetic archive without writing.
    Doctor {
        workspace: PathBuf,
        #[arg(long, value_name = "TRUSTED_EXTERNAL_FILE")]
        binding: PathBuf,
        #[arg(long, value_name = "TRUSTED_EXTERNAL_FILE")]
        baseline: PathBuf,
    },
    /// Inspect documents without changing them.
    #[command(subcommand)]
    Docs(Docs),
    /// Manage a local index for verified synthetic storage.
    #[command(subcommand)]
    Index(Index),
    /// Plan, approve, apply and undo filing in a synthetic archive.
    #[command(subcommand)]
    Filing(Filing),
    /// Inspect or import synthetic mail without changing a mailbox.
    #[command(subcommand)]
    Mail(Mail),
    /// Track administrative work and inspect its history.
    #[command(subcommand)]
    Work(Work),
    /// Draft, approve and verify replies without sending mail.
    #[command(subcommand)]
    Reply(reply_cli::Reply),
    /// Evaluate owner-written filing rules without changing anything.
    #[command(subcommand)]
    Rule(Rule),
    #[command(name = milton::RULE_CHILD_COMMAND, hide = true)]
    RuleChild,
    /// Check existing storage without changing it.
    #[command(subcommand)]
    Storage(Storage),
    /// Create milton.toml in an existing directory without overwriting it.
    Init { path: PathBuf },
    /// Read and validate a workspace without changing it.
    Status {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
}

#[derive(Subcommand)]
enum Index {
    /// Create a new store in an empty private state directory.
    Init(IndexPaths),
    /// Check an existing store without changing it.
    Status(IndexPaths),
    /// Resolve an interrupted database commit and verify the store.
    Recover(IndexPaths),
    /// Refresh paths and paired Markdown, upgrading the store if necessary.
    Refresh(IndexPaths),
    /// Read PDF, JPEG, PNG and TIFF text from the last refresh.
    Read {
        #[command(flatten)]
        paths: IndexPaths,
        /// Try previously failed files again.
        #[arg(long)]
        retry: bool,
    },
    /// Show retained text for a path from search or relative to the archive.
    Text {
        #[command(flatten)]
        paths: IndexPaths,
        #[arg(value_name = "ARCHIVE_PATH")]
        archive_path: String,
    },
    /// Inspect published locations and explicit document assertions.
    Inspect(IndexPaths),
    /// List extraction attempts in recorded order without paths or text.
    Attempts(IndexPaths),
    /// Extract one verified synthetic P5 scan (trusted qualification builds only).
    Extract {
        #[command(flatten)]
        paths: IndexPaths,
        #[arg(long)]
        generation: String,
        #[arg(long)]
        occurrence: String,
        /// Independently trusted lowercase SHA-256 of the entire original.
        #[arg(long)]
        input_sha256: String,
        /// Explicit retry of the latest failed or interrupted attempt.
        #[arg(long)]
        prior_id: Option<String>,
    },
    /// Assert one document with one or more explicitly selected forms.
    AssertDocument {
        #[command(flatten)]
        paths: IndexPaths,
        /// Published generation from index inspect.
        #[arg(long)]
        generation: String,
        /// Comma-separated occurrence IDs. Repeat for each representation.
        #[arg(long, value_name = "ID,...")]
        representation: Vec<String>,
    },
    /// Rebuild search terms from the last refresh without rescanning the archive.
    Rebuild(IndexPaths),
    /// Search the last refresh without changing it.
    Search {
        #[command(flatten)]
        paths: IndexPaths,
        /// Words in this order. A number of four or more characters is found with or without spaces and punctuation.
        query: String,
    },
}

#[derive(clap::Args)]
struct IndexPaths {
    workspace: PathBuf,
    #[arg(long, value_name = "TRUSTED_EXTERNAL_FILE")]
    binding: PathBuf,
    #[arg(long, value_name = "PRIVATE_EXTERNAL_DIRECTORY")]
    state: PathBuf,
}

#[derive(Subcommand)]
enum Storage {
    /// Verify a workspace and its archive against a trusted external binding.
    Verify {
        workspace: PathBuf,
        #[arg(long, value_name = "TRUSTED_EXTERNAL_FILE")]
        binding: PathBuf,
    },
}

#[derive(Subcommand)]
enum Filing {
    /// Suggest a category from document text or a paired note, and record a plan.
    ///
    /// Run `milton index read` first for PDFs and supported images.
    Plan {
        #[command(flatten)]
        paths: IndexPaths,
        /// Current generation from index inspect.
        #[arg(long)]
        generation: String,
        /// Occurrence ID from index inspect.
        #[arg(long)]
        occurrence: String,
        /// Owner-written Lua source.
        #[arg(long, value_name = "RULE_LUA")]
        rule: PathBuf,
        /// Allowed category. Repeat for each category.
        #[arg(long = "category", required = true)]
        categories: Vec<String>,
    },
    /// Explicitly approve one exact plan after checking it is still current.
    Approve(FilingPlanArgs),
    /// Apply or continue applying an approved plan without replacing files.
    Apply(FilingPlanArgs),
    /// Undo or continue undoing a plan without replacing files.
    Undo(FilingPlanArgs),
    /// List plans and their state in recording order without reading document files.
    List(IndexPaths),
}

#[derive(clap::Args)]
struct FilingPlanArgs {
    #[command(flatten)]
    paths: IndexPaths,
    /// Plan ID from filing plan or filing list.
    #[arg(long)]
    plan: String,
}

#[derive(Subcommand)]
enum Rule {
    /// Evaluate one rule against an explicit synthetic observation.
    Preview {
        /// Version 2 or 3 observation JSON.
        #[arg(long, value_name = "INPUT_JSON")]
        input: PathBuf,
        /// Owner-written Lua source.
        #[arg(long, value_name = "RULE_LUA")]
        rule: PathBuf,
    },
    /// Compare two rules against the same explicit synthetic observation.
    Diff {
        /// Version 2 or 3 observation JSON.
        #[arg(long, value_name = "INPUT_JSON")]
        input: PathBuf,
        /// Old owner-written Lua source.
        #[arg(long, value_name = "OLD_LUA")]
        from: PathBuf,
        /// New owner-written Lua source.
        #[arg(long, value_name = "NEW_LUA")]
        to: PathBuf,
    },
}

#[derive(Subcommand)]
enum Mail {
    /// Report headers, body types and attachments in one local EML file.
    Inspect {
        #[arg(value_name = "FILE.EML")]
        file: PathBuf,
    },
    /// Archive one local EML file or finish an interrupted import.
    Import {
        #[command(flatten)]
        paths: IndexPaths,
        /// Single-link EML file outside the archive.
        #[arg(long, value_name = "FILE.EML")]
        file: PathBuf,
    },
    /// Fetch and import one page of synthetic mail using Himalaya v3.0.0.
    Fetch {
        #[command(flatten)]
        paths: IndexPaths,
        /// Absolute path to an owner-trusted Himalaya executable.
        #[arg(long)]
        program: PathBuf,
        /// Absolute path to its trusted configuration.
        #[arg(long)]
        config: PathBuf,
        /// Account name in the Himalaya configuration.
        #[arg(long)]
        account: String,
        /// Mailbox name or alias (defaults to the account's inbox).
        #[arg(long)]
        mailbox: Option<String>,
        /// Maximum messages to fetch, from 1 to 100.
        #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(u8).range(1..=100))]
        limit: u8,
        /// Seconds allowed for the listing and for each message, from 1 to 3600.
        #[arg(long, value_name = "SECONDS", default_value_t = 120, value_parser = clap::value_parser!(u16).range(1..=3600))]
        timeout: u16,
    },
    /// List message records and the source of each attachment.
    List(IndexPaths),
    /// Cancel an interrupted mail import that has not been published.
    Cancel(IndexPaths),
}

#[derive(Subcommand)]
enum Docs {
    /// List originals, paired sidecars and possible orphans in the configured archive.
    Inventory { workspace: PathBuf },
}

fn fail(message: impl std::fmt::Display, status: i32) -> ! {
    // stderr may share the same broken pipe as stdout. Preserve the exit status.
    let _ = writeln!(io::stderr(), "{message}");
    std::process::exit(status);
}

fn json_error(code: &str, message: String, status: i32) -> ! {
    fail(
        terminal_json(
            &serde_json::json!({"error": {"code": code, "message": message}}).to_string(),
        ),
        status,
    );
}

fn rule_error(cli: &Cli, action: &str, code: &str, error: impl std::fmt::Display) -> ! {
    if cli.json {
        json_error(code, error.to_string(), 1);
    }
    fail(format_args!("Rule {action} failed ({code}): {error}"), 1);
}

fn main() -> Result<()> {
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        let args = || std::env::args_os().skip(1).take_while(|arg| arg != "--");
        let command = args().find(|arg| arg != "--json");
        if error.use_stderr()
            && let Some(
                name @ ("index"
                | "baseline"
                | "doctor"
                | "rule"
                | "filing"
                | "mail"
                | "work"
                | "reply"
                | milton::RULE_CHILD_COMMAND),
            ) = command.as_ref().and_then(|arg| arg.to_str())
        {
            let message = format!("Invalid {name} arguments. See 'milton {name} --help'.");
            if args().any(|arg| arg == "--json") {
                json_error("invalid_arguments", message, error.exit_code());
            }
            fail(message, error.exit_code());
        }
        if error.use_stderr()
            && command.is_some_and(|arg| arg == "docs" || arg == "storage")
            && args().any(|arg| arg == "--json")
        {
            json_error("invalid_arguments", error.to_string(), error.exit_code());
        }
        error.exit()
    });
    if let Err(error) = run(&cli) {
        if cli.json && matches!(cli.command, Command::Docs(_)) {
            json_error("inventory_failed", format!("{error:#}"), 1);
        }
        return Err(error);
    }
    Ok(())
}

fn index_result<T>(cli: &Cli, result: Result<T, milton::IndexError>) -> Result<T> {
    match result {
        Err(error) if cli.json => json_error(error.code(), error.to_string(), 1),
        other => Ok(other?),
    }
}

fn filing_result<T>(cli: &Cli, result: Result<T, milton::IndexError>) -> Result<T> {
    use milton::IndexError::*;
    let error = match result {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let message = match error {
        NotRefreshed => {
            "Filing needs a refreshed index. Run `milton index refresh`, then select the document with `milton index inspect`."
        }
        StaleGeneration => {
            "The generation is stale. Select the document again with `milton index inspect`."
        }
        Busy => {
            "The workspace or index is busy. Wait for the other command to finish and try again."
        }
        Empty => {
            "The index is not initialized. Check the state directory; for a new store run `milton index init`."
        }
        OccurrenceNotPresent => "Select an occurrence with `milton index inspect`.",
        other => return index_result(cli, Err(other)),
    };
    if cli.json {
        json_error(error.code(), message.into(), 1);
    }
    anyhow::bail!("{message}")
}

fn evidence(cli: &Cli, result: Result<impl serde::Serialize, milton::IndexError>) -> Result<()> {
    print_evidence(cli, index_result(cli, result)?)
}

fn print_evidence(cli: &Cli, report: impl serde::Serialize) -> Result<()> {
    let text = if cli.json {
        serde_json::to_string(&report)?
    } else {
        serde_json::to_string_pretty(&report)?
    };
    let text = terminal_json(&text);
    write_report(cli, |out| writeln!(out, "{text}"));
    Ok(())
}

fn mail_evidence<T: serde::Serialize>(
    cli: &Cli,
    result: Result<T, milton::IndexError>,
    text: impl FnOnce(&mut io::StdoutLock<'_>, T) -> io::Result<()>,
) -> Result<()> {
    use milton::{IndexError::*, MailError};
    let error = match result {
        Ok(report) if cli.json => return print_evidence(cli, report),
        Ok(report) => {
            write_report(cli, |out| text(out, report));
            return Ok(());
        }
        Err(error) => error,
    };
    let message = match error {
        NotRefreshed => "Run `milton index refresh` to enable mail intake in this store.".into(),
        Empty => "Check the state directory. For a new store, run `milton index init` and `milton index refresh`.".into(),
        Busy => "The workspace or index is busy. Wait for the other command to finish and retry.".into(),
        Verification(_) => "Check that the verified workspace, archive and trusted binding are available, then retry.".into(),
        State | Database => "Check the private index state and its backups. Do not initialize a replacement for an existing store.".into(),
        Mail(MailError::InvalidFile) => "Use the physical path to a readable, single-link EML file outside the archive, with no symlink components.".into(),
        Mail(error @ (MailError::SizeLimit | MailError::PartLimit | MailError::DepthLimit | MailError::HeaderLimit)) => {
            format!("{error} Use a smaller synthetic EML file.")
        }
        _ => error.to_string(),
    };
    if cli.json {
        json_error(error.code(), message, 1);
    }
    fail(
        format_args!("Mail intake failed ({}): {message}", error.code()),
        1,
    );
}

fn print_mail_import(out: &mut impl Write, report: milton::MailImport) -> io::Result<()> {
    use milton::{MailImportStatus::*, MailPartAction::*};
    let status = match report.status {
        Imported => "Imported",
        AlreadyImported => "Already imported",
    };
    let message = report.message;
    writeln!(out, "{status}: {}", message.sha256)?;
    writeln!(out, "Folder: {:?}", message.folder)?;
    for part in message.parts {
        write!(out, "  {:?}", part.position)?;
        if let Some(name) = part.name {
            write!(out, " {name:?}")?;
        }
        let reason = match part.action {
            Saved | Reused => {
                let description = if part.action == Saved {
                    "Saved as"
                } else {
                    "Already in the archive at"
                };
                writeln!(
                    out,
                    ": {description} {:?}",
                    part.path.as_deref().unwrap_or("path not recorded")
                )?;
                continue;
            }
            Inline => "inline part",
            Forwarded => "forwarded message",
            Damaged => "damaged part",
            Embedded => "not a separate attachment",
        };
        writeln!(out, ": Kept only in message.eml ({reason}).")?;
    }
    for problem in message.problems {
        writeln!(out, "  {:?} {}", problem.position, problem.kind)?;
    }
    writeln!(out, "Run `milton index refresh` to update search.")
}

fn print_mail_fetch(out: &mut impl Write, report: &milton::MailFetch) -> io::Result<()> {
    use milton::MailFetchOutcome::*;
    for entry in &report.messages {
        write!(
            out,
            "{}: {:?}: ",
            entry.position,
            entry.subject.as_deref().unwrap_or("No subject")
        )?;
        let (status, message) = match &entry.outcome {
            Imported { message } => ("Imported", message),
            AlreadyImported { message } => ("Already imported", message),
            Failed { error, .. } => {
                writeln!(out, "Failed: {error}")?;
                continue;
            }
        };
        writeln!(out, "{status} into {:?}", message.folder)?;
        for problem in &message.problems {
            writeln!(out, "  {:?} {}", problem.position, problem.kind)?;
        }
    }
    if let Some(diagnostic) = &report.listing_diagnostic {
        writeln!(
            out,
            "Himalaya reported {} listing error(s). {diagnostic}",
            report.listing_errors
        )?;
    } else if report.messages.is_empty() {
        writeln!(out, "No messages listed.")?;
    }
    if report.stopped.is_some() {
        writeln!(out, "Stopped before handling every listed message.")?;
    }
    if report.more {
        writeln!(
            out,
            "The mailbox contains more messages than this fetch looked at."
        )?;
    }
    Ok(())
}

fn print_mail_listing(out: &mut impl Write, report: milton::MailListing) -> io::Result<()> {
    use milton::MailState::*;
    if report.messages.is_empty() {
        return writeln!(out, "No mail imports.");
    }
    for entry in report.messages {
        let state = match entry.state {
            Pending => "pending",
            Published => "published",
            Conflict => "conflict",
            Imported => "imported",
            Cancelled => "cancelled",
        };
        writeln!(
            out,
            "{state} {} {:?}",
            entry.message.sha256, entry.message.folder
        )?;
    }
    for entry in report.attachments {
        write!(out, "Attachment {}", entry.sha256)?;
        if let Some(path) = entry.path {
            write!(out, " at {path:?}")?;
        }
        writeln!(out, ": sources {}", entry.messages.join(", "))?;
    }
    Ok(())
}

fn print_mail_cancel(out: &mut impl Write, report: milton::MailCancellation) -> io::Result<()> {
    match report {
        milton::MailCancellation::Cancelled { sha256 } => {
            writeln!(out, "Cancelled mail import: {sha256}")
        }
        milton::MailCancellation::NothingPending => writeln!(out, "No pending mail import."),
    }
}

fn print_mail(cli: &Cli, report: milton::MailInspection) -> Result<()> {
    if cli.json {
        return print_evidence(cli, report);
    }
    let headers = report.headers;
    write_report(cli, |out| {
        writeln!(
            out,
            "File: {} bytes (SHA-256 {})",
            report.file.size, report.file.sha256
        )?;
        for (name, values) in [
            ("From", headers.from),
            ("To", headers.to),
            ("Cc", headers.cc),
            ("Subject", headers.subject),
            ("Date", headers.date),
            ("Message-ID", headers.message_id),
        ] {
            writeln!(out, "{name}: {values:?}")?;
        }
        let yes_no = |has_body| if has_body { "yes" } else { "no" };
        writeln!(
            out,
            "Body: plain text {}; HTML {}",
            yes_no(report.has_text_body),
            yes_no(report.has_html_body)
        )?;
        writeln!(out, "Parts: {}", report.parts.len())?;
        for part in report.parts {
            let disposition = match part.disposition {
                milton::MailDisposition::Inline => "inline",
                milton::MailDisposition::Attachment => "attachment",
            };
            write!(out, "  {:?} {disposition}", part.position)?;
            for (label, value) in [
                ("name", part.name),
                ("type", part.content_type),
                ("Content-ID", part.content_id),
            ] {
                if let Some(value) = value {
                    write!(out, "; {label} {value:?}")?;
                }
            }
            match part.decoded {
                Some(bytes) => writeln!(out, "; {} bytes (SHA-256 {})", bytes.size, bytes.sha256)?,
                None => writeln!(out, "; no decoded byte evidence")?,
            }
        }
        writeln!(out, "Problems: {}", report.problems.len())?;
        for problem in report.problems {
            writeln!(out, "  {:?} {}", problem.position, problem.kind)?;
        }
        Ok(())
    });
    Ok(())
}

// Escape characters that JSON allows but a terminal may act on or hide.
fn terminal_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c >= '\x7f' && c.escape_debug().next() == Some('\\') {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn write_report(cli: &Cli, emit: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>) {
    let mut out = io::stdout().lock();
    if emit(&mut out).and_then(|()| out.flush()).is_err() {
        let message = "Cannot write report to stdout.";
        if cli.json {
            json_error("output_failed", message.into(), 1);
        }
        fail(format_args!("Error: {message}"), 1);
    }
}

fn print_document_read(cli: &Cli, p: &IndexPaths, retry: bool) -> Result<()> {
    let report = index_result(
        cli,
        milton::read_documents(
            &p.workspace,
            &p.binding,
            &p.state,
            retry,
            |path, position, total| {
                if !cli.json {
                    eprintln!("reading {position} of {total}: {}", path.escape_debug());
                }
            },
        ),
    )?;
    if cli.json {
        print_evidence(cli, &report)?;
    } else {
        write_report(cli, |out| {
            writeln!(
                out,
                "Read: {}; already read: {}; without text: {}; failed: {}",
                report.read,
                report.already_read,
                report.without_text,
                report.failed.len()
            )?;
            for entry in &report.failed {
                let hint = if entry.reason == "refresh_required" {
                    " (refresh and run again)"
                } else {
                    ""
                };
                write!(
                    out,
                    "  {}: {}{hint}",
                    entry.path.escape_debug(),
                    entry.reason
                )?;
                if !entry.failed_pages.is_empty() {
                    write!(out, " (failed pages: {})", page_ranges(&entry.failed_pages))?;
                }
                writeln!(out)?;
            }
            for path in &report.without_text_paths {
                writeln!(out, "  {}: no text", path.escape_debug())?;
            }
            for (extension, count) in &report.skipped {
                writeln!(
                    out,
                    "Skipped unsupported {}: {count}",
                    extension.escape_debug()
                )?;
            }
            if let Some(error) = &report.stopped {
                writeln!(out, "Stopped: {error}")?;
            }
            Ok(())
        });
    }
    if !report.failed.is_empty() || report.stopped.is_some() {
        std::process::exit(1);
    }
    Ok(())
}

fn print_filing_text(
    out: &mut impl Write,
    evidence: Option<&milton::FilingTextEvidence>,
) -> io::Result<()> {
    use milton::FilingTextEvidence::*;
    let shortened = match evidence {
        None => return Ok(()),
        Some(Note { shortened }) => {
            writeln!(out, "Rule text: Paired note (empty if absent).")?;
            *shortened
        }
        Some(Document {
            recorded_at,
            recognized_pages,
            failed_pages,
            failure,
            empty,
            shortened,
            notes_shortened,
        }) => {
            writeln!(
                out,
                "Rule text: Document text recorded at {}.",
                recorded_at.escape_debug()
            )?;
            if !recognized_pages.is_empty() {
                writeln!(out, "Recognized pages: {}.", page_ranges(recognized_pages))?;
            }
            if let Some(reason) = failure {
                let what = if *empty {
                    "could not be read"
                } else {
                    "only partly read"
                };
                writeln!(out, "Document {what} ({}).", reason.escape_debug())?;
            } else if *empty {
                writeln!(out, "No text found in the document.")?;
            }
            if !failed_pages.is_empty() {
                writeln!(
                    out,
                    "Pages without recognition: {}.",
                    page_ranges(failed_pages)
                )?;
            }
            if *notes_shortened {
                writeln!(out, "Paired note shortened to fit the rule input limit.")?;
            }
            *shortened
        }
    };
    if shortened {
        writeln!(out, "Rule text shortened to fit the 64 KiB limit.")?;
    }
    Ok(())
}

fn page_ranges(mut pages: &[usize]) -> String {
    let mut ranges = Vec::new();
    while let Some((&start, rest)) = pages.split_first() {
        let run = rest
            .iter()
            .zip(pages)
            .take_while(|(next, prior)| prior.checked_add(1) == Some(**next))
            .count();
        let end = pages[run];
        ranges.push(if start == end {
            start.to_string()
        } else {
            format!("{start}–{end}")
        });
        pages = &rest[run..];
    }
    ranges.join(", ")
}

fn print_document_text(out: &mut impl Write, text: &str) -> io::Result<()> {
    let mut begin = 0;
    for (i, c) in text.char_indices() {
        if c != '\n' && (c.is_control() || (c >= '\x7f' && c.escape_debug().next() == Some('\\'))) {
            out.write_all(&text.as_bytes()[begin..i])?;
            write!(out, "{}", c.escape_debug())?;
            begin = i + c.len_utf8();
        }
    }
    out.write_all(&text.as_bytes()[begin..])?;
    if !text.is_empty() && !text.ends_with('\n') {
        writeln!(out)?;
    }
    Ok(())
}

fn run(cli: &Cli) -> Result<()> {
    let (path, workspace, label) = match &cli.command {
        Command::Baseline { workspace, binding } => {
            let report = match milton::capture_baseline(workspace, binding) {
                Err(error) if cli.json => json_error(error.code(), error.to_string(), 1),
                result => result?,
            };
            return print_evidence(cli, report);
        }
        Command::Doctor {
            workspace,
            binding,
            baseline,
        } => {
            let report = match milton::doctor(workspace, binding, baseline) {
                Err(error) if cli.json => json_error(error.code(), error.to_string(), 1),
                result => result?,
            };
            if cli.json {
                print_evidence(cli, &report)?;
            } else {
                write_report(cli, |out| {
                    writeln!(out, "Findings: {}", report.findings.len())?;
                    for finding in &report.findings {
                        writeln!(out, "  {finding}")?;
                    }
                    Ok(())
                });
            }
            if !report.findings.is_empty() {
                std::process::exit(3);
            }
            return Ok(());
        }
        Command::Index(command) => {
            let result = match command {
                Index::Init(p) => milton::init_index(&p.workspace, &p.binding, &p.state),
                Index::Status(p) => milton::index_status(&p.workspace, &p.binding, &p.state),
                Index::Recover(p) => {
                    let report = index_result(
                        cli,
                        milton::recover_index(&p.workspace, &p.binding, &p.state),
                    )?;
                    if cli.json {
                        return print_evidence(cli, report);
                    }
                    let message = if report.recovered {
                        "Leftover journal resolved."
                    } else {
                        "Nothing to recover."
                    };
                    write_report(cli, |out| {
                        writeln!(
                            out,
                            "Index verified (schema {}). {message}",
                            report.schema_version
                        )
                    });
                    return Ok(());
                }
                Index::Refresh(p) => milton::refresh_index(&p.workspace, &p.binding, &p.state),
                Index::Read { paths: p, retry } => {
                    return print_document_read(cli, p, *retry);
                }
                Index::Text {
                    paths: p,
                    archive_path,
                } => {
                    let report = index_result(
                        cli,
                        milton::read_document_text(
                            &p.workspace,
                            &p.binding,
                            &p.state,
                            archive_path,
                        ),
                    )?;
                    if cli.json {
                        return print_evidence(cli, report);
                    }
                    if !report.failed_pages.is_empty() {
                        eprintln!(
                            "Missing recognition on pages: {}",
                            page_ranges(&report.failed_pages)
                        );
                    }
                    write_report(cli, |out| print_document_text(out, &report.text));
                    return Ok(());
                }
                Index::Rebuild(p) => milton::rebuild_index(&p.workspace, &p.binding, &p.state),
                Index::Extract {
                    paths: p,
                    generation,
                    occurrence,
                    input_sha256,
                    prior_id,
                } => {
                    let attempt = index_result(
                        cli,
                        milton::extract_configured_scan(
                            &p.workspace,
                            &p.binding,
                            &p.state,
                            &milton::Generation(generation.clone()),
                            &milton::OccurrenceId(occurrence.clone()),
                            input_sha256,
                            prior_id.clone().map(milton::AttemptId).as_ref(),
                        ),
                    )?;
                    if attempt.status != milton::ExtractionStatus::Succeeded {
                        if cli.json {
                            fail(
                                terminal_json(&serde_json::json!({"error": {"code": "extraction_failed", "message": "Extraction failed."}, "attempt": attempt}).to_string()),
                                1,
                            );
                        }
                        fail(terminal_json(&serde_json::to_string_pretty(&attempt)?), 1);
                    }
                    return print_evidence(cli, attempt);
                }
                Index::Attempts(p) => {
                    return evidence(
                        cli,
                        milton::inspect_extraction_attempts(&p.workspace, &p.binding, &p.state),
                    );
                }
                Index::Inspect(p) => {
                    return evidence(
                        cli,
                        milton::inspect_index(&p.workspace, &p.binding, &p.state),
                    );
                }
                Index::AssertDocument {
                    paths: p,
                    generation,
                    representation,
                } => {
                    let groups: Vec<_> = representation
                        .iter()
                        .map(|group| {
                            group
                                .split(',')
                                .map(|s| milton::OccurrenceId(s.into()))
                                .collect()
                        })
                        .collect();
                    return evidence(
                        cli,
                        milton::assert_document(
                            &p.workspace,
                            &p.binding,
                            &p.state,
                            &milton::Generation(generation.clone()),
                            &groups,
                        ),
                    );
                }
                Index::Search { paths: p, query } => {
                    let report = index_result(
                        cli,
                        milton::search_index_report(&p.workspace, &p.binding, &p.state, query),
                    )?;
                    if cli.json {
                        return print_evidence(cli, report);
                    } else {
                        println!("Hits: {}", report.hits.len());
                        for milton::EnrichedSearchHit {
                            hit,
                            extraction_match,
                            document_text_match,
                        } in report.hits
                        {
                            print!("  {} {}", hit.occurrence_id, hit.path.escape_debug());
                            if hit.path_match {
                                print!(" [path]");
                            }
                            if hit.sidecar_match
                                && let Some(path) = hit.sidecar
                            {
                                print!(" [sidecar: {}]", path.escape_debug());
                            }
                            if let Some(source) = extraction_match {
                                print!(" [extraction: {}]", source.attempt_id.0);
                            }
                            if document_text_match {
                                print!(" [document text]");
                            }
                            println!();
                        }
                        if report.without_current_text != 0 {
                            let refresh = if report.withheld_text_hits != 0 {
                                "Run `milton index refresh`, then `milton index read`."
                            } else {
                                "Run `milton index read`."
                            };
                            println!(
                                "Documents without current text: {}. {refresh}",
                                report.without_current_text
                            );
                        }
                    }
                    return Ok(());
                }
            };
            let report = index_result(cli, result)?;
            if cli.json {
                return print_evidence(cli, report);
            } else {
                println!("Index ready (schema {}).", report.schema_version);
            }
            return Ok(());
        }
        Command::Filing(Filing::Plan {
            paths: p,
            generation,
            occurrence,
            rule,
            categories,
        }) => {
            let report = filing_result(
                cli,
                std::env::current_exe()
                    .map_err(|_| milton::IndexError::Rule(milton::RuleError::RuleFailed))
                    .and_then(|executable| {
                        milton::plan_filing(
                            &p.workspace,
                            &p.binding,
                            &p.state,
                            &milton::FilingRequest {
                                generation: &milton::Generation(generation.clone()),
                                occurrence_id: &milton::OccurrenceId(occurrence.clone()),
                                rule,
                                categories,
                                executable: &executable,
                            },
                        )
                    }),
            )?;
            if cli.json {
                return print_evidence(cli, report);
            }
            write_report(cli, |out| {
                let Some(plan) = report else {
                    return writeln!(out, "Rule suggests nothing.");
                };
                let e = &plan.evidence;
                writeln!(out, "Plan: {}\nCategory: {}", plan.plan_id, e.category)?;
                print_filing_text(out, e.text_evidence.as_ref())?;
                if e.create_category {
                    writeln!(out, "The category folder would be created.")?;
                }
                for file in std::iter::once(&e.original).chain(e.sidecar.as_ref()) {
                    writeln!(
                        out,
                        "{:?} -> {:?} (SHA-256 {})",
                        file.from, file.to, file.sha256
                    )?;
                }
                writeln!(
                    out,
                    "Rule revision: {}\nRuntime revision: {}\nInput revision: {}",
                    e.rule_revision, e.runtime_revision, e.input_revision
                )
            });
            return Ok(());
        }
        Command::Filing(Filing::Approve(FilingPlanArgs { paths: p, plan })) => {
            let report = filing_result(
                cli,
                milton::approve_filing(&p.workspace, &p.binding, &p.state, plan),
            )?;
            if cli.json {
                return print_evidence(cli, report);
            }
            write_report(cli, |out| {
                writeln!(out, "Approved plan: {}", report.plan_id)?;
                print_filing_text(out, report.text_evidence.as_ref())
            });
            return Ok(());
        }
        Command::Filing(Filing::Apply(args) | Filing::Undo(args)) => {
            let undo = matches!(cli.command, Command::Filing(Filing::Undo(_)));
            let FilingPlanArgs { paths: p, plan } = args;
            let run = if undo {
                milton::undo_filing
            } else {
                milton::apply_filing
            };
            let report = filing_result(cli, run(&p.workspace, &p.binding, &p.state, plan))?;
            if cli.json {
                return print_evidence(cli, report);
            }
            write_report(cli, |out| {
                let action = if undo { "Undone" } else { "Applied" };
                writeln!(out, "{action} plan: {}", report.plan_id)?;
                if report.moves.is_empty() {
                    writeln!(out, "No files needed moving.")?;
                }
                for file in report.moves {
                    writeln!(out, "{:?} -> {:?}", file.from, file.to)?;
                }
                if undo {
                    writeln!(out, "Any category folder remains, even if empty.")?;
                }
                writeln!(
                    out,
                    "Run `milton index refresh` when done to update search."
                )
            });
            return Ok(());
        }
        Command::Filing(Filing::List(p)) => {
            let plans =
                filing_result(cli, milton::list_filing(&p.workspace, &p.binding, &p.state))?;
            if cli.json {
                return print_evidence(cli, plans);
            }
            write_report(cli, |out| {
                if plans.is_empty() {
                    return writeln!(out, "No filing plans.");
                }
                for entry in plans {
                    let state = match entry.state {
                        milton::FilingState::Proposed => "proposed",
                        milton::FilingState::Approved => "approved",
                        milton::FilingState::Interrupted => "interrupted",
                        milton::FilingState::Applied => "applied",
                        milton::FilingState::Undone => "undone",
                        milton::FilingState::Stale => "stale",
                    };
                    let file = &entry.plan.evidence.original;
                    writeln!(
                        out,
                        "{state} {} {:?} -> {:?}",
                        entry.plan.plan_id, file.from, file.to
                    )?;
                }
                Ok(())
            });
            return Ok(());
        }
        Command::Reply(command) => return reply_cli::run(cli, command),
        Command::Work(command) => {
            return work_cli::run(cli, command);
        }
        Command::Mail(Mail::Import { paths: p, file }) => {
            return mail_evidence(
                cli,
                milton::import_mail(&p.workspace, &p.binding, &p.state, file),
                |out, report| print_mail_import(out, report),
            );
        }
        Command::Mail(Mail::Fetch {
            paths: p,
            program,
            config,
            account,
            mailbox,
            limit,
            timeout,
        }) => {
            let request = milton::MailFetchRequest {
                program,
                config,
                account,
                mailbox: mailbox.as_deref(),
                limit: *limit,
                timeout: std::time::Duration::from_secs((*timeout).into()),
            };
            let report = match milton::fetch_mail(&p.workspace, &p.binding, &p.state, &request) {
                Ok(report) => report,
                Err(milton::MailFetchError::Index(error)) => {
                    return mail_evidence(
                        cli,
                        Err::<milton::MailFetch, _>(error),
                        |out, report| print_mail_fetch(out, &report),
                    );
                }
                Err(error) if cli.json => json_error(error.code(), error.to_string(), 1),
                Err(error) => fail(
                    format_args!("Mail fetch failed ({}): {error}", error.code()),
                    1,
                ),
            };
            if cli.json {
                print_evidence(cli, &report)?;
            } else {
                write_report(cli, |out| print_mail_fetch(out, &report));
            }
            if let Some(error) = report.stopped {
                return mail_evidence(cli, Err::<(), _>(error), |_, ()| Ok(()));
            }
            if report.has_failures() {
                std::process::exit(1);
            }
            return Ok(());
        }
        Command::Mail(Mail::List(p)) => {
            return mail_evidence(
                cli,
                milton::list_mail(&p.workspace, &p.binding, &p.state),
                |out, report| print_mail_listing(out, report),
            );
        }
        Command::Mail(Mail::Cancel(p)) => {
            return mail_evidence(
                cli,
                milton::cancel_mail_import(&p.workspace, &p.binding, &p.state),
                |out, report| print_mail_cancel(out, report),
            );
        }
        Command::Mail(Mail::Inspect { file }) => {
            let report = match milton::inspect_mail(file) {
                Err(error) if cli.json => json_error(error.code(), error.to_string(), 1),
                Err(error) => fail(
                    format_args!("Mail inspection failed ({}): {error}", error.code()),
                    1,
                ),
                Ok(report) => report,
            };
            return print_mail(cli, report);
        }
        Command::Rule(Rule::Preview { input, rule }) => {
            let report = std::env::current_exe()
                .map_err(|_| milton::RuleError::RuleFailed)
                .and_then(|executable| milton::preview_rule_files(&executable, input, rule))
                .unwrap_or_else(|error| rule_error(cli, "preview", error.code(), error));
            if cli.json {
                return print_evidence(cli, report);
            }
            write_report(cli, |out| match report.preview.proposal {
                Some(proposal) => writeln!(
                    out,
                    "Suggested category: {}\nEvidence: generation {}, occurrence {}, SHA-256 {}",
                    proposal.category,
                    proposal.generation.0,
                    proposal.occurrence_id.0,
                    proposal.sha256
                ),
                None => writeln!(out, "Rule suggests nothing."),
            });
            return Ok(());
        }
        Command::Rule(Rule::Diff { input, from, to }) => {
            use milton::RuleChange::*;

            let report = std::env::current_exe()
                .map_err(|_| milton::RuleDiffError::Input(milton::RuleError::RuleFailed))
                .and_then(|executable| milton::diff_rule_files(&executable, input, from, to))
                .unwrap_or_else(|error| rule_error(cli, "diff", error.code(), error));
            if cli.json {
                return print_evidence(cli, report);
            }
            let old = report.from.category().unwrap_or("no suggestion");
            let new = report.to.category().unwrap_or("no suggestion");
            write_report(cli, |out| match report.kind {
                Unchanged => writeln!(out, "Unchanged: {new}"),
                Added => writeln!(out, "Added: {new}"),
                Removed => writeln!(out, "Removed: {old}"),
                Changed => writeln!(out, "Changed: {old} -> {new}"),
            });
            return Ok(());
        }
        Command::RuleChild => {
            if milton::run_rule_child(io::stdin().lock(), io::stdout().lock()).is_err() {
                fail(milton::RuleError::RuleFailed, 1);
            }
            return Ok(());
        }
        Command::Storage(Storage::Verify { workspace, binding }) => {
            if let Err(error) = milton::verify_storage(workspace, binding) {
                if cli.json {
                    json_error(error.code(), error.to_string(), 1);
                }
                return Err(error.into());
            }
            if cli.json {
                return print_evidence(cli, serde_json::json!({"verified":true}));
            } else {
                println!("Workspace and archive verified.");
            }
            return Ok(());
        }
        Command::Docs(Docs::Inventory { workspace }) => {
            let report = milton::inventory(workspace)?;
            if cli.json {
                return print_evidence(cli, report);
            } else {
                println!("Documents: {}", report.documents.len());
                for document in &report.documents {
                    if let Some(sidecar) = &document.sidecar {
                        println!(
                            "  {} -> {}",
                            document.path.escape_debug(),
                            sidecar.escape_debug()
                        );
                    }
                }
                println!("Missing sidecars: {}", report.missing_sidecars.len());
                for path in &report.missing_sidecars {
                    println!("  {}", path.escape_debug());
                }
                println!("Orphan sidecars: {}", report.orphan_sidecars.len());
                for path in &report.orphan_sidecars {
                    println!("  {}", path.escape_debug());
                }
            }
            return Ok(());
        }
        Command::Init { path } => (path, Workspace::init(path)?, "Initialized"),
        Command::Status { path } => (path, Workspace::open(path)?, "Workspace"),
    };
    if cli.json {
        return print_evidence(cli, workspace);
    } else {
        println!(
            "{label}: {} (format {})",
            path.display(),
            workspace.format_version
        );
    }
    Ok(())
}
