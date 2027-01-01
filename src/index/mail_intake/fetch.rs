use super::{ImportedMessage, MailImport, MailImportStatus, import_bytes, pending, writer};
use crate::{IndexError, MailBytes, MailError, adapter, mail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env,
    ffi::OsString,
    fmt,
    path::Path,
    process::{Command, ExitStatus},
    time::Duration,
};

pub struct MailFetchRequest<'a> {
    pub program: &'a Path,
    pub config: &'a Path,
    pub account: &'a str,
    pub mailbox: Option<&'a str>,
    pub limit: u8,
    /// Longest time for each run of the program: one listing or one message.
    pub timeout: Duration,
}

#[derive(Debug, Serialize)]
pub struct MailFetch {
    pub messages: Vec<FetchedMail>,
    pub listing_errors: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listing_diagnostic: Option<String>,
    pub more: bool,
}

#[derive(Debug, Serialize)]
pub struct FetchedMail {
    pub position: usize,
    pub subject: Option<String>,
    #[serde(flatten)]
    pub outcome: MailFetchOutcome,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MailFetchOutcome {
    Imported { message: ImportedMessage },
    AlreadyImported { message: ImportedMessage },
    Failed { code: &'static str, error: String },
}

impl MailFetch {
    pub fn has_failures(&self) -> bool {
        self.listing_errors != 0
            || self
                .messages
                .iter()
                .any(|entry| matches!(entry.outcome, MailFetchOutcome::Failed { .. }))
    }
}

#[derive(Debug)]
pub enum MailFetchError {
    InvalidRequest,
    ListFailed,
    InvalidListing,
    Index(IndexError),
}

impl MailFetchError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "mail_fetch_invalid_request",
            Self::ListFailed => "mail_fetch_list_failed",
            Self::InvalidListing => "mail_fetch_invalid_listing",
            Self::Index(error) => error.code(),
        }
    }
}

const LIST_COMMAND: &str = "\"$program\" --config=\"$config\" --account=\"$account\" envelope list --mailbox=\"$mailbox\" --page=1 --page-size=\"$limit\" --json";
const READ_ERROR: &str = "Himalaya did not finish reading the message. Use `--timeout` to allow more time. To diagnose, run `\"$program\" --config=\"$config\" --account=\"$account\" message read --mailbox=\"$mailbox\" --raw -- \"$id\" >/dev/null` with your own values.";

impl fmt::Display for MailFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest => f.write_str("Use absolute program and config paths, nonempty account and mailbox names, and a limit from 1 to 100 and a timeout above zero."),
            Self::ListFailed => write!(f, "Himalaya could not list the mailbox. Use `--timeout` to allow more time. To diagnose, run `{LIST_COMMAND}` with your own values."),
            Self::InvalidListing => write!(f, "Himalaya returned an invalid mailbox listing. To diagnose, run `{LIST_COMMAND}` with your own values."),
            Self::Index(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for MailFetchError {}

impl From<IndexError> for MailFetchError {
    fn from(error: IndexError) -> Self {
        Self::Index(error)
    }
}

// Himalaya v3.0.0 unified list output. Nullable keys still have to be present.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    envelopes: Vec<Envelope>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_page: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    total: Option<u64>,
    errors: Vec<ItemError>,
}

#[derive(Deserialize)]
struct Envelope {
    id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    subject: Option<String>,
    // Not comparable across backends: Gmail estimates and mbox lists before
    // stripping store fields. The JSON page does not identify its backend.
    #[serde(rename = "size", deserialize_with = "Deserialize::deserialize")]
    _size: Option<u64>,
}

#[derive(Deserialize)]
struct ItemError {
    #[serde(rename = "id", deserialize_with = "Deserialize::deserialize")]
    _id: Option<String>,
    #[serde(rename = "code", deserialize_with = "Deserialize::deserialize")]
    _code: Option<String>,
    #[serde(rename = "error")]
    _error: String,
    #[serde(rename = "sources")]
    _sources: Vec<String>,
}

impl MailFetchRequest<'_> {
    fn run(
        &self,
        id: Option<&str>,
        stdout: usize,
    ) -> Result<(Vec<u8>, ExitStatus), adapter::AdapterError> {
        let mut config = OsString::from("--config=");
        config.push(self.config);
        let mut cmd = Command::new(self.program);
        cmd.env_clear()
            .envs(
                [
                    "HOME",
                    "XDG_CONFIG_HOME",
                    "XDG_DATA_HOME",
                    "XDG_RUNTIME_DIR",
                    "DBUS_SESSION_BUS_ADDRESS",
                ]
                .into_iter()
                .filter_map(|key| env::var_os(key).map(|value| (key, value))),
            )
            .current_dir("/")
            .arg(config)
            .arg(format!("--account={}", self.account))
            .args(if id.is_some() {
                ["message", "read"]
            } else {
                ["envelope", "list"]
            })
            .arg(format!("--mailbox={}", self.mailbox.unwrap_or("inbox")));
        if let Some(id) = id {
            cmd.args(["--raw", "--", id]);
        } else {
            cmd.args(["--page=1", &format!("--page-size={}", self.limit), "--json"]);
        }
        let limits = adapter::Limits {
            input: 0,
            stdout,
            stderr: 64 * 1024,
            time: self.timeout,
        };
        adapter::run_bounded_bytes(cmd, &[], &limits, &mut false, true)
    }

    fn list(&self) -> Result<Page, MailFetchError> {
        let (bytes, status) = self
            .run(None, 1024 * 1024)
            .map_err(|_| MailFetchError::ListFailed)?;
        if !matches!(status.code(), Some(0 | 3)) {
            return Err(MailFetchError::ListFailed);
        }
        let page: Page =
            serde_json::from_slice(&bytes).map_err(|_| MailFetchError::InvalidListing)?;
        let mut ids = BTreeSet::new();
        if page.envelopes.len() > usize::from(self.limit)
            || status.success() != page.errors.is_empty()
            || page.next_page.as_ref().is_some_and(String::is_empty)
            || page
                .envelopes
                .iter()
                .any(|item| item.id.is_empty() || item.id.contains('\0') || !ids.insert(&item.id))
        {
            return Err(MailFetchError::InvalidListing);
        }
        Ok(page)
    }

    fn read(&self, id: &str) -> Result<Vec<u8>, MailFetchOutcome> {
        match self.run(Some(id), mail::FILE_LIMIT) {
            Ok((raw, status)) if status.success() => Ok(raw),
            Err(adapter::AdapterError::StdoutLimit) => Err(mail_failure(MailError::SizeLimit)),
            _ => Err(MailFetchOutcome::Failed {
                code: "mail_fetch_read_failed",
                error: READ_ERROR.into(),
            }),
        }
    }
}

impl From<MailImport> for MailFetchOutcome {
    fn from(import: MailImport) -> Self {
        let MailImport { status, message } = import;
        match status {
            MailImportStatus::Imported => Self::Imported { message },
            MailImportStatus::AlreadyImported => Self::AlreadyImported { message },
        }
    }
}

fn mail_failure(error: MailError) -> MailFetchOutcome {
    MailFetchOutcome::Failed {
        code: error.code(),
        error: error.to_string(),
    }
}

/// Fetch one bounded page from an owner-trusted Himalaya v3.0.0 program.
/// Only the exact bytes returned on successful reads are offered to mail import.
pub fn fetch_mail(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    request: &MailFetchRequest<'_>,
) -> Result<MailFetch, MailFetchError> {
    if !(request.program.is_absolute()
        && request.config.is_absolute()
        && !request.account.is_empty()
        && !request.account.contains('\0')
        && request
            .mailbox
            .is_none_or(|name| !name.is_empty() && !name.contains('\0'))
        && (1..=100).contains(&request.limit)
        && !request.timeout.is_zero())
    {
        return Err(MailFetchError::InvalidRequest);
    }
    let pending_hash = writer(workspace, binding, state, |db, _, _| {
        Ok(pending(db)?.map(|record| record.message.sha256))
    })?;
    let Page {
        envelopes,
        next_page,
        total,
        errors,
    } = request.list()?;
    let listing_errors = errors.len();
    let more = next_page.is_some()
        || total.is_some_and(|count| count > (envelopes.len() + listing_errors) as u64);
    let mut outcomes: Vec<_> = (0..envelopes.len()).map(|_| None).collect();
    let import = |raw: Vec<u8>| {
        writer(workspace, binding, state, |db, verified, recheck| {
            import_bytes(db, verified, recheck, Some(&raw))
        })
    };
    if let Some(hash) = pending_hash {
        let mut found = false;
        // Retry only earlier nonmatches after the pending import finishes; do
        // not buffer a whole page of raw messages just for interrupted recovery.
        for (envelope, outcome) in envelopes.iter().zip(&mut outcomes) {
            match request.read(&envelope.id) {
                Ok(raw) if MailBytes::of(&raw).sha256 == hash => {
                    *outcome = Some(import(raw)?.into());
                    found = true;
                    break;
                }
                Ok(_) => (),
                Err(error) => *outcome = Some(error),
            }
        }
        if !found {
            return Err(IndexError::MailInProgress.into());
        }
    }
    let mut messages = Vec::with_capacity(envelopes.len());
    for (i, (envelope, outcome)) in envelopes.into_iter().zip(outcomes).enumerate() {
        let outcome = match outcome {
            Some(outcome) => outcome,
            None => match request.read(&envelope.id) {
                Ok(raw) => match import(raw) {
                    Ok(imported) => imported.into(),
                    Err(IndexError::Mail(error)) => mail_failure(error),
                    Err(error) => return Err(error.into()),
                },
                Err(error) => error,
            },
        };
        messages.push(FetchedMail {
            position: i + 1,
            subject: envelope.subject,
            outcome,
        });
    }
    Ok(MailFetch {
        messages,
        listing_errors,
        listing_diagnostic: (listing_errors != 0)
            .then(|| format!("To diagnose, run `{LIST_COMMAND}` with your own values.")),
        more,
    })
}
