use super::{Cli, IndexPaths, fail, json_error, print_evidence, write_report};
use clap::Subcommand;
use milton::{DueDate, IndexError, WorkChange, WorkEdit, WorkState, WorkUpdate, WorkVersion};
use std::io::{self, Write};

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
    },
    /// Show every version of one item, current version last.
    Show(Number),
    /// Edit the title, party or due date of an item.
    Edit {
        #[command(flatten)]
        target: Number,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        party: Option<String>,
        #[arg(long, conflicts_with = "party")]
        clear_party: bool,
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
        let p = &self.paths;
        milton::change_work(&p.workspace, &p.binding, &p.state, self.parse()?, change)
    }
}

fn due_date(due: &Option<String>) -> Result<Option<DueDate>, IndexError> {
    due.as_deref().map(str::parse).transpose()
}

pub(super) fn run(cli: &Cli, command: &Work) -> anyhow::Result<()> {
    let update = match command {
        Work::List { paths: p, all } => {
            return listing(
                cli,
                milton::list_work(&p.workspace, &p.binding, &p.state, *all),
                false,
            );
        }
        Work::Show(target) => {
            let p = &target.paths;
            let history = target
                .parse()
                .and_then(|n| milton::show_work(&p.workspace, &p.binding, &p.state, n));
            return listing(cli, history, true);
        }
        Work::Add {
            paths: p,
            kind,
            title,
            party,
            due,
        } => kind.parse().and_then(|kind| {
            milton::add_work(
                &p.workspace,
                &p.binding,
                &p.state,
                kind,
                title,
                party.as_deref(),
                due_date(due)?,
            )
        }),
        Work::Edit {
            target,
            title,
            party,
            clear_party,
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

fn listing(
    cli: &Cli,
    result: Result<Vec<WorkVersion>, IndexError>,
    history: bool,
) -> anyhow::Result<()> {
    report(cli, result, |out, items| {
        if items.is_empty() {
            return writeln!(out, "No work items.");
        }
        for item in items {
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
            if history && let Some(note) = item.note {
                write!(out, " (note: {})", quoted(&note))?;
            }
            writeln!(out)?;
        }
        Ok(())
    })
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
