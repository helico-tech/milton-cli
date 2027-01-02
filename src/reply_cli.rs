use super::{
    Cli, IndexPaths, fail, json_error, print_evidence, terminal_json, work_cli::path_text,
    write_report,
};
use clap::Subcommand;
use milton::{IndexError, ReplyReport, ReplySummary, ReplyTextCheck};
use std::{
    io::{self, Write},
    path::PathBuf,
};

#[derive(Subcommand)]
pub(super) enum Reply {
    /// Record an immutable proposed reply for a work item.
    Draft {
        #[command(flatten)]
        paths: IndexPaths,
        /// Work number from work add or work list.
        work_number: u32,
        /// Recipient address (repeat for additional addresses).
        #[arg(long, required = true)]
        to: Vec<String>,
        #[arg(long)]
        subject: String,
        /// Local UTF-8 file containing the proposed text.
        #[arg(long)]
        text: PathBuf,
        /// Document path from the archive root (repeat for additional documents).
        #[arg(long)]
        file: Vec<PathBuf>,
    },
    /// Show the exact proposed reply and any approval and sent evidence.
    Show(Number),
    /// Approve the newest draft after rechecking its documents; do not send it.
    Approve(Number),
    /// Record a matching imported message as sent evidence.
    Sent {
        #[command(flatten)]
        target: Number,
        /// Completed import folder from mail list, or its archive-relative message.eml path.
        #[arg(long)]
        message: PathBuf,
    },
    /// List replies and their states in recording order.
    List {
        #[command(flatten)]
        paths: IndexPaths,
        /// Find text in recipients, subjects, bodies or document paths (case-insensitive).
        #[arg(long)]
        find: Option<String>,
    },
}

#[derive(clap::Args)]
pub(super) struct Number {
    #[command(flatten)]
    paths: IndexPaths,
    /// Reply number from reply draft or reply list.
    number: u32,
}

pub(super) fn run(cli: &Cli, command: &Reply) -> anyhow::Result<()> {
    let p = match command {
        Reply::Draft { paths, .. }
        | Reply::List { paths, .. }
        | Reply::Show(Number { paths, .. })
        | Reply::Approve(Number { paths, .. })
        | Reply::Sent {
            target: Number { paths, .. },
            ..
        } => paths.checked(cli)?,
    };
    let result = match command {
        Reply::Draft {
            work_number,
            to,
            subject,
            text,
            file,
            ..
        } => milton::read_reply_text(text).and_then(|text| {
            milton::draft_reply(
                &p.workspace,
                &p.binding,
                &p.state,
                *work_number,
                milton::ReplyDraft {
                    recipients: to,
                    subject,
                    text: &text,
                    files: &file.iter().map(|file| file.as_path()).collect::<Vec<_>>(),
                },
            )
        }),
        Reply::Show(Number { number, .. }) => {
            milton::show_reply(&p.workspace, &p.binding, &p.state, *number)
        }
        Reply::Approve(Number { number, .. }) => {
            milton::approve_reply(&p.workspace, &p.binding, &p.state, *number)
        }
        Reply::Sent {
            target: Number { number, .. },
            message,
        } => milton::mark_reply_sent(&p.workspace, &p.binding, &p.state, *number, message),
        Reply::List { find, .. } => {
            let items = checked(
                cli,
                milton::list_replies(&p.workspace, &p.binding, &p.state, find.as_deref()),
            );
            if cli.json {
                return print_evidence(cli, items);
            }
            write_report(cli, |out| {
                if items.is_empty() {
                    writeln!(out, "No matching replies.")?;
                }
                for reply in &items {
                    summary_line(out, reply)?;
                }
                Ok(())
            });
            return Ok(());
        }
    };
    let reply = checked(cli, result);
    if cli.json {
        return print_evidence(cli, reply);
    }
    write_report(cli, |out| detail(out, reply));
    Ok(())
}

fn checked<T>(cli: &Cli, result: Result<T, IndexError>) -> T {
    let error = match result {
        Ok(result) => return result,
        Err(error) => error,
    };
    let message = match error {
        IndexError::NotRefreshed => {
            "Run `milton index refresh` to enable replies in this store.".into()
        }
        _ => terminal_json(&error.to_string()),
    };
    if cli.json {
        json_error(error.code(), message, 1);
    }
    fail(
        format_args!("Reply command failed ({}): {message}", error.code()),
        1,
    );
}

fn text_result(check: ReplyTextCheck) -> &'static str {
    match check {
        ReplyTextCheck::Exact => "plain text is exactly the approved text after normalization",
        ReplyTextCheck::WithOtherText => {
            "plain text contains the approved text; read the message for other content"
        }
        ReplyTextCheck::HtmlOnly => "text not compared (HTML only)",
    }
}

pub(super) fn summary_line(out: &mut impl Write, reply: &ReplySummary) -> io::Result<()> {
    write!(
        out,
        "Reply #{} for work #{}: {}{} — {}",
        reply.number,
        reply.work_number,
        reply.state.as_str(),
        if reply.newest { " (newest)" } else { "" },
        path_text(&reply.subject),
    )?;
    if let Some(check) = reply
        .text_check
        .filter(|check| *check != ReplyTextCheck::Exact)
    {
        write!(out, " — {}", text_result(check))?;
    }
    if let Some(count) = reply.unapproved_inline_images.filter(|&count| count > 0) {
        write!(out, " — inline images not approved: {count}")?;
    }
    if reply.bcc_count > 0 {
        write!(
            out,
            " — Bcc, not approved: {}{}",
            reply.bcc_count,
            unreadable_bcc(reply.unreadable_bcc)
        )?;
    } else if reply.unreadable_bcc {
        write!(out, " — Bcc, not approved: unreadable")?;
    }
    writeln!(out)
}

fn unreadable_bcc(unreadable: bool) -> &'static str {
    if unreadable {
        " (some addresses unreadable)"
    } else {
        ""
    }
}

fn detail(out: &mut impl Write, reply: ReplyReport) -> io::Result<()> {
    let content = reply.content;
    writeln!(
        out,
        "Reply #{} for work #{}: {}{}",
        reply.number,
        reply.work_number,
        reply.state.as_str(),
        if reply.newest { " (newest)" } else { "" }
    )?;
    writeln!(out, "Drafted: {}", reply.drafted_at)?;
    if let Some(time) = reply.approved_at {
        writeln!(out, "Approved: {time}")?;
    }
    for recipient in &content.recipients {
        writeln!(out, "To: {}", path_text(recipient))?;
    }
    writeln!(out, "Subject: {}", path_text(&content.subject))?;
    writeln!(out, "Text:")?;
    for line in content.text.split('\n') {
        writeln!(out, "  {}", path_text(line))?;
    }
    writeln!(out, "End text.")?;
    writeln!(out, "Documents:")?;
    if content.documents.is_empty() {
        writeln!(out, "  None")?;
    }
    for file in content.documents {
        writeln!(
            out,
            "  {} ({} bytes; SHA-256 {})",
            path_text(&file.path),
            file.size,
            file.sha256
        )?;
    }
    if let Some(sent) = reply.sent {
        let msg = sent.message;
        writeln!(out, "Sent recorded: {}", sent.recorded_at)?;
        writeln!(
            out,
            "  Message: {} ({} bytes; SHA-256 {})",
            path_text(&msg.path),
            msg.bytes.size,
            msg.bytes.sha256
        )?;
        writeln!(
            out,
            "  Documents and To/Cc recipients match; {}.",
            text_result(msg.text_check)
        )?;
        writeln!(
            out,
            "  Inline images not approved: {}.",
            msg.unapproved_inline_images
        )?;
        if !msg.bcc.is_empty() || msg.unreadable_bcc || msg.bcc_omitted > 0 {
            write!(out, "  Bcc, not approved: ")?;
            if msg.bcc.is_empty() {
                write!(out, "unreadable")?;
            } else {
                write!(
                    out,
                    "{}{}",
                    msg.bcc
                        .iter()
                        .map(|addr| path_text(addr))
                        .collect::<Vec<_>>()
                        .join(", "),
                    unreadable_bcc(msg.unreadable_bcc)
                )?;
            }
            if msg.bcc_omitted > 0 {
                write!(out, " ({} omitted)", msg.bcc_omitted)?;
            }
            writeln!(out)?;
        }
        for signature in msg.signatures {
            writeln!(
                out,
                "  Signature: {} ({} bytes); Milton did not check it.",
                signature
                    .name
                    .as_deref()
                    .map_or_else(|| "unnamed".into(), path_text),
                signature.size
            )?;
        }
        if msg.subjects != [content.subject.as_str()] {
            writeln!(out, "  Approved subject: {}", path_text(&content.subject))?;
            writeln!(
                out,
                "  Message subject(s): {}",
                if msg.subjects.is_empty() {
                    "missing".into()
                } else {
                    terminal_json(&format!("{:?}", msg.subjects))
                }
            )?;
        }
        write!(
            out,
            "  From (as stated): {}",
            if msg.from.is_empty() {
                "missing or unreadable".into()
            } else {
                terminal_json(&format!("{:?}", msg.from))
            }
        )?;
        if msg.from_omitted > 0 {
            write!(out, " ({} omitted)", msg.from_omitted)?;
        }
        writeln!(out)?;
        writeln!(
            out,
            "  Date (as stated): {}",
            msg.date
                .as_deref()
                .map_or_else(|| "missing or unreadable".into(), path_text)
        )?;
    }
    Ok(())
}
