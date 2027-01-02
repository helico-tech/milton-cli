use super::{Cli, IndexPaths, fail, json_error, print_evidence, terminal_json, write_report};
use clap::Subcommand;
use milton::{
    DueDate, IndexError, WorkChange, WorkDraft, WorkEdit, WorkEvent, WorkEvidenceChange,
    WorkEvidenceStatus, WorkState, WorkUpdate, WorkVersion,
};
use std::{
    io::{self, Write},
    path::PathBuf,
};

#[derive(Subcommand)]
pub(super) enum Work {
    /// Record a new open item and print its number.
    Add {
        #[command(flatten)]
        paths: IndexPaths,
        /// Task, expectation or obligation (use lowercase).
        #[arg(long)]
        kind: String,
        #[arg(long)]
        title: String,
        /// Required for an expectation or obligation.
        #[arg(long)]
        party: Option<String>,
        /// Group this item in a named case.
        #[arg(long)]
        case: Option<String>,
        #[arg(long, value_name = "YYYY-MM-DD")]
        due: Option<String>,
    },
    /// List open items, earliest due first, followed by undated items.
    List {
        #[command(flatten)]
        paths: IndexPaths,
        /// Include done and dropped items.
        #[arg(long)]
        all: bool,
        /// Include only items in this case.
        #[arg(long)]
        case: Option<String>,
    },
    /// Show the item's history, linked evidence and imported source messages.
    Show(Number),
    /// Link the current bytes of one archive file.
    Link {
        #[command(flatten)]
        target: Number,
        /// File path from the archive root, without the archive folder name.
        #[arg(long)]
        file: PathBuf,
    },
    /// Remove an evidence link by current file bytes or recorded SHA-256.
    Unlink {
        #[command(flatten)]
        target: Number,
        /// File path from the archive root, without the archive folder name.
        #[arg(long, required_unless_present = "sha256")]
        file: Option<PathBuf>,
        /// Recorded SHA-256 from work show (use for changed or missing files).
        #[arg(long, conflicts_with = "file")]
        sha256: Option<String>,
    },
    /// Edit the title, party, case or due date of an item.
    Edit {
        #[command(flatten)]
        target: Number,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        party: Option<String>,
        #[arg(long, conflicts_with = "party")]
        clear_party: bool,
        #[arg(long)]
        case: Option<String>,
        #[arg(long, conflicts_with = "case")]
        clear_case: bool,
        #[arg(long, value_name = "YYYY-MM-DD")]
        due: Option<String>,
        #[arg(long, conflicts_with = "due")]
        clear_due: bool,
    },
    /// Mark an item done.
    Done(Transition),
    /// Drop an item without deleting it.
    Drop(Transition),
    /// Return an item to the open list.
    Reopen(Transition),
}

#[derive(clap::Args)]
pub(super) struct Number {
    #[command(flatten)]
    paths: IndexPaths,
    /// Number from work add or work list.
    #[arg(allow_negative_numbers = true)]
    number: String,
}

#[derive(clap::Args)]
pub(super) struct Transition {
    #[command(flatten)]
    target: Number,
    #[arg(long)]
    note: Option<String>,
}

impl Number {
    fn parse(&self) -> Result<u32, IndexError> {
        if !self.number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(IndexError::InvalidWorkNumber);
        }
        self.number
            .parse()
            .map_err(|_| IndexError::InvalidWorkNumber)
    }

    fn change(&self, change: WorkChange<'_>) -> Result<WorkUpdate, IndexError> {
        let p = self.paths.resolve()?;
        milton::change_work(&p.workspace, &p.binding, &p.state, self.parse()?, change)
    }
}

fn due_date(due: &Option<String>) -> Result<Option<DueDate>, IndexError> {
    due.as_deref().map(str::parse).transpose()
}

pub(super) fn run(cli: &Cli, command: &Work) -> anyhow::Result<()> {
    let update = match command {
        Work::List {
            paths: p,
            all,
            case,
        } => {
            let p = p.checked(cli)?;
            return listing(
                cli,
                milton::list_work(&p.workspace, &p.binding, &p.state, *all, case.as_deref()),
                !*all && case.is_some(),
            );
        }
        Work::Show(target) => {
            let p = target.paths.checked(cli)?;
            let shown = target
                .parse()
                .and_then(|n| milton::show_work(&p.workspace, &p.binding, &p.state, n));
            return report(cli, shown, |out, shown| {
                for event in shown.history {
                    let linked = matches!(event, WorkEvent::Linked(_));
                    match event {
                        WorkEvent::Version(item) => item_line(out, item, true)?,
                        WorkEvent::Linked(file) | WorkEvent::Unlinked(file) => {
                            let label = if linked { "linked" } else { "unlinked" };
                            writeln!(
                                out,
                                "  {} {label} {} ({} bytes; SHA-256 {})",
                                file.recorded_at,
                                path_text(&file.path),
                                file.size,
                                file.sha256
                            )?;
                        }
                    }
                }
                if !shown.evidence.is_empty() {
                    writeln!(out, "Linked evidence:")?;
                }
                for evidence in shown.evidence {
                    let file = evidence.file;
                    writeln!(
                        out,
                        "  {} ({} bytes; SHA-256 {}; linked {})",
                        path_text(&file.path),
                        file.size,
                        file.sha256,
                        file.recorded_at
                    )?;
                    for source in evidence.messages {
                        writeln!(
                            out,
                            "    imported message {} (SHA-256 {})",
                            path_text(&source.path),
                            source.sha256
                        )?;
                    }
                }
                if !shown.replies.is_empty() {
                    writeln!(out, "Replies:")?;
                    for reply in &shown.replies {
                        super::reply_cli::summary_line(out, reply)?;
                    }
                }
                Ok(())
            });
        }
        Work::Link { target, file } => {
            return evidence_change(cli, target, WorkEvidenceChange::Link(file));
        }
        Work::Unlink {
            target,
            file,
            sha256,
        } => {
            let change = match (file, sha256) {
                (Some(path), _) => WorkEvidenceChange::UnlinkFile(path),
                (_, Some(digest)) => WorkEvidenceChange::UnlinkSha256(digest),
                _ => unreachable!("clap requires --file or --sha256"),
            };
            return evidence_change(cli, target, change);
        }
        Work::Add {
            paths: p,
            kind,
            title,
            party,
            case,
            due,
        } => kind.parse().and_then(|kind| {
            let p = p.resolve()?;
            milton::add_work(
                &p.workspace,
                &p.binding,
                &p.state,
                WorkDraft {
                    kind,
                    title,
                    party: party.as_deref(),
                    due: due_date(due)?,
                    case: case.as_deref(),
                },
            )
        }),
        Work::Edit {
            target,
            title,
            party,
            clear_party,
            case,
            clear_case,
            due,
            clear_due,
        } => due_date(due).and_then(|due| {
            target.change(WorkChange::Edit(WorkEdit {
                title: title.as_deref(),
                party: if *clear_party {
                    Some(None)
                } else {
                    party.as_deref().map(Some)
                },
                case: if *clear_case {
                    Some(None)
                } else {
                    case.as_deref().map(Some)
                },
                due: if *clear_due {
                    Some(None)
                } else {
                    due.map(Some)
                },
            }))
        }),
        Work::Done(args) | Work::Drop(args) | Work::Reopen(args) => {
            let state = match command {
                Work::Done(_) => WorkState::Done,
                Work::Drop(_) => WorkState::Dropped,
                _ => WorkState::Open,
            };
            args.target.change(WorkChange::SetState {
                state,
                note: args.note.as_deref(),
            })
        }
    };
    report(cli, update, |out, update| {
        let item = update.item;
        if !update.changed {
            writeln!(out, "Work #{} unchanged.", item.number)
        } else if item.version == 1 {
            writeln!(out, "Added work #{}.", item.number)
        } else {
            writeln!(
                out,
                "Recorded work #{} version {} ({}): {}.",
                item.number,
                item.version,
                item.state.as_str(),
                quoted(&item.title)
            )
        }
    })
}

/// Quote owner text so it can't be confused with labels. Recorded text has no control characters.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

pub(super) fn path_text(path: &str) -> String {
    terminal_json(&format!("{path:?}"))
}

fn evidence_change(
    cli: &Cli,
    target: &Number,
    change: WorkEvidenceChange<'_>,
) -> anyhow::Result<()> {
    let p = target.paths.checked(cli)?;
    let update = target
        .parse()
        .and_then(|n| milton::change_work_evidence(&p.workspace, &p.binding, &p.state, n, change));
    report(cli, update, |out, update| {
        use WorkEvidenceStatus::*;
        let number = update.number;
        let sha256 = update.sha256;
        let path = update.path.as_deref().map(path_text);
        let recorded = path.as_deref().unwrap_or_default();
        match update.status {
            Linked => writeln!(
                out,
                "Linked evidence for work #{number}: {recorded} (SHA-256 {sha256})."
            ),
            Unlinked => writeln!(
                out,
                "Unlinked evidence for work #{number}: {recorded} (SHA-256 {sha256})."
            ),
            AlreadyLinked => writeln!(
                out,
                "Bytes already linked to work #{number} as {recorded} (SHA-256 {sha256})."
            ),
            NotLinked => {
                write!(out, "Bytes")?;
                if let Some(path) = path {
                    write!(out, " from {path}")?;
                }
                writeln!(
                    out,
                    " (SHA-256 {sha256}) are not linked to work #{number}. Use --sha256 from `milton work show` to unlink recorded bytes."
                )
            }
        }
    })
}

fn listing(
    cli: &Cli,
    result: Result<Vec<WorkVersion>, IndexError>,
    filtered_open: bool,
) -> anyhow::Result<()> {
    report(cli, result, |out, items| {
        if items.is_empty() {
            if filtered_open {
                return writeln!(
                    out,
                    "No open work items in this case. Use --all to include done and dropped items."
                );
            }
            return writeln!(out, "No work items.");
        }
        for item in items {
            item_line(out, item, false)?;
        }
        Ok(())
    })
}

fn item_line(out: &mut io::StdoutLock<'_>, item: WorkVersion, history: bool) -> io::Result<()> {
    write!(out, "#{} ", item.number)?;
    if history {
        write!(out, "v{} {} ", item.version, item.recorded_at)?;
    }
    write!(out, "{} {}", item.state.as_str(), item.kind.as_str())?;
    if let Some(due) = item.due {
        write!(out, " due {}", due.as_str())?;
    }
    write!(out, ": {}", quoted(&item.title))?;
    if let Some(party) = item.party {
        write!(out, " (party: {})", quoted(&party))?;
    }
    if let Some(case) = item.case {
        write!(out, " (case: {})", quoted(&case))?;
    }
    if history && let Some(note) = item.note {
        write!(out, " (note: {})", quoted(&note))?;
    }
    writeln!(out)
}

fn report<T: serde::Serialize>(
    cli: &Cli,
    result: Result<T, IndexError>,
    text: impl FnOnce(&mut io::StdoutLock<'_>, T) -> io::Result<()>,
) -> anyhow::Result<()> {
    let error = match result {
        Ok(report) if cli.json => return print_evidence(cli, report),
        Ok(report) => {
            write_report(cli, |out| text(out, report));
            return Ok(());
        }
        Err(error) => error,
    };
    use IndexError::*;
    let message = match error {
        NotRefreshed => "Run `milton index refresh` to enable work records in this store.".into(),
        Empty => "Check the state directory. For a new store, run `milton index init` and `milton index refresh`.".into(),
        Busy => "The workspace or index is busy. Wait for the other command to finish and retry.".into(),
        Verification(_) => "Check that the verified workspace, archive and trusted binding are available, then retry.".into(),
        State | Database => "Check the private index state and its backups. Do not initialize a replacement for an existing store.".into(),
        _ => error.to_string(),
    };
    if cli.json {
        json_error(error.code(), message, 1);
    }
    fail(
        format_args!("Work command failed ({}): {message}", error.code()),
        1,
    );
}
