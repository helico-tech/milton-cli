use super::{
    IndexError, Result, StoreMode, commit_checkpoint, mail_intake, with_checked_store, with_store,
    work,
};
use crate::{MailBytes, mail, storage};
use mail_parser::{HeaderForm, HeaderName};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::Read,
    path::Path,
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub(super) const MIGRATION: &str = "
    CREATE TABLE reply_drafts (
        number INTEGER PRIMARY KEY CHECK(number BETWEEN 1 AND 4294967295),
        work_number INTEGER NOT NULL,
        work_version INTEGER NOT NULL,
        content TEXT NOT NULL,
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        FOREIGN KEY (work_number,work_version) REFERENCES work_versions(number,version)
    ) STRICT;
    CREATE INDEX reply_work ON reply_drafts(work_number,number);
    CREATE TABLE reply_approvals (
        number INTEGER PRIMARY KEY REFERENCES reply_drafts(number),
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
    ) STRICT;
    CREATE TABLE reply_sent (
        number INTEGER PRIMARY KEY REFERENCES reply_approvals(number),
        import_sequence INTEGER NOT NULL UNIQUE REFERENCES mail_imports(sequence),
        evidence TEXT NOT NULL,
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
    ) STRICT;
    PRAGMA user_version=13;";

const REPLY_TEXT_LIMIT: usize = 64 * 1024;
const COUNT_LIMIT: usize = 32;

pub struct ReplyDraft<'a> {
    pub recipients: &'a [String],
    pub subject: &'a str,
    pub text: &'a str,
    pub files: &'a [&'a Path],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ReplyContent {
    pub recipients: Vec<String>,
    pub subject: String,
    pub text: String,
    pub documents: Vec<ReplyDocument>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReplyDocument {
    pub path: String,
    pub size: i64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyState {
    Draft,
    Approved,
    Sent,
}

impl ReplyState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Approved => "approved",
            Self::Sent => "sent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyTextCheck {
    Exact,
    WithOtherText,
    HtmlOnly,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ReplyMessage {
    pub path: String,
    pub bytes: MailBytes,
    pub subjects: Vec<String>,
    /// From and Date are claims in the message, not verified identities or times.
    pub from: Vec<String>,
    pub from_omitted: usize,
    pub bcc: Vec<String>,
    pub bcc_omitted: usize,
    pub unreadable_bcc: bool,
    pub date: Option<String>,
    pub text_check: ReplyTextCheck,
    pub signatures: Vec<mail::ReplySignature>,
    pub unapproved_inline_images: usize,
}

#[derive(Debug, Serialize)]
pub struct SentReply {
    #[serde(flatten)]
    pub message: ReplyMessage,
    pub recorded_at: String,
}

#[derive(Debug, Serialize)]
pub struct ReplyReport {
    pub number: u32,
    pub work_number: u32,
    pub newest: bool,
    pub state: ReplyState,
    #[serde(flatten)]
    pub content: ReplyContent,
    pub drafted_at: String,
    pub approved_at: Option<String>,
    pub sent: Option<SentReply>,
}

#[derive(Debug, Serialize)]
pub struct ReplySummary {
    pub number: u32,
    pub work_number: u32,
    pub newest: bool,
    pub state: ReplyState,
    pub subject: String,
    pub text_check: Option<ReplyTextCheck>,
    pub bcc_count: usize,
    pub unreadable_bcc: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unapproved_inline_images: Option<usize>,
}

#[derive(Debug)]
pub struct ReplyMismatch {
    pub missing_documents: Vec<String>,
    pub extra_attachments: Vec<ExtraAttachment>,
    pub missing_recipients: Vec<String>,
    pub extra_recipients: Vec<String>,
    pub unreadable_recipients: bool,
    pub text_check: Option<ReplyTextCheck>,
    pub approved_subject: String,
    pub message_subjects: Vec<String>,
}

#[derive(Debug)]
pub struct ExtraAttachment {
    pub name: Option<String>,
    pub size: usize,
}

pub(super) fn short_name(name: &str) -> String {
    let mut chars = name.chars();
    let prefix: String = chars.by_ref().take(120).collect();
    format!(
        "{prefix:?}{}",
        if chars.next().is_some() { "…" } else { "" }
    )
}

fn names<T>(
    f: &mut fmt::Formatter<'_>,
    items: &[T],
    label: &str,
    render: impl Fn(&T) -> String,
) -> fmt::Result {
    const LIMIT: usize = 8;
    if !items.is_empty() {
        let shown = items
            .iter()
            .take(LIMIT)
            .map(render)
            .collect::<Vec<_>>()
            .join(", ");
        write!(f, " {label}: {shown}")?;
        if items.len() > LIMIT {
            write!(f, " ({} more)", items.len() - LIMIT)?;
        }
        f.write_str(".")?;
    }
    Ok(())
}

impl fmt::Display for ReplyMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Message does not match the approved reply.")?;
        names(f, &self.missing_documents, "Missing documents", |name| {
            short_name(name)
        })?;
        names(f, &self.extra_attachments, "Extra attachments", |part| {
            part.name
                .as_deref()
                .map_or_else(|| format!("({} bytes)", part.size), short_name)
        })?;
        let same_names: Vec<_> = self
            .missing_documents
            .iter()
            .filter_map(|path| {
                let name = Path::new(path).file_name()?.to_str()?;
                self.extra_attachments
                    .iter()
                    .any(|part| part.name.as_deref() == Some(name))
                    .then_some(name)
            })
            .collect();
        names(f, &same_names, "Same name, different bytes", |name| {
            short_name(name)
        })?;
        names(f, &self.missing_recipients, "Missing recipients", |name| {
            short_name(name)
        })?;
        names(f, &self.extra_recipients, "Extra recipients", |name| {
            short_name(name)
        })?;
        if self.unreadable_recipients {
            f.write_str(" Some To or Cc addresses could not be read.")?;
        }
        match self.text_check {
            None => f.write_str(
                " Approved text not found as whole words. Mail programs can rewrite links.",
            )?,
            Some(ReplyTextCheck::HtmlOnly) => f.write_str(" Text was not compared (HTML only).")?,
            _ => (),
        }
        if self.message_subjects != [self.approved_subject.as_str()] {
            write!(
                f,
                " Approved subject: {};",
                short_name(&self.approved_subject)
            )?;
            if self.message_subjects.is_empty() {
                f.write_str(" message subject missing.")?;
            } else {
                names(f, &self.message_subjects, "message subjects", |name| {
                    short_name(name)
                })?;
            }
        }
        f.write_str(" You can still keep the message as evidence with `milton work link`.")
    }
}

const SELECT: &str = "SELECT d.number, d.work_number, d.content, d.recorded_at,
    NOT EXISTS (SELECT 1 FROM reply_drafts newer WHERE newer.work_number=d.work_number AND newer.number>d.number),
    a.recorded_at, s.evidence, s.recorded_at
    FROM reply_drafts d LEFT JOIN reply_approvals a USING(number) LEFT JOIN reply_sent s USING(number)";

fn decode<T: serde::de::DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(column)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn row(r: &Row<'_>) -> rusqlite::Result<ReplyReport> {
    let approved_at: Option<String> = r.get(5)?;
    let sent = match r.get(7)? {
        Some(recorded_at) => Some(SentReply {
            message: decode(r, 6)?,
            recorded_at,
        }),
        None => None,
    };
    let state = match (&approved_at, &sent) {
        (_, Some(_)) => ReplyState::Sent,
        (Some(_), None) => ReplyState::Approved,
        _ => ReplyState::Draft,
    };
    Ok(ReplyReport {
        number: r.get(0)?,
        work_number: r.get(1)?,
        content: decode(r, 2)?,
        drafted_at: r.get(3)?,
        newest: r.get(4)?,
        approved_at,
        sent,
        state,
    })
}

fn load(db: &Connection, number: u32) -> Result<ReplyReport> {
    db.query_row(&format!("{SELECT} WHERE d.number=?"), [number], row)
        .optional()?
        .ok_or(IndexError::ReplyNotFound)
}

fn ready(schema: u32) -> Result<()> {
    (schema >= 13).then_some(()).ok_or(IndexError::NotRefreshed)
}

fn write(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    checkpoint: &str,
    change: impl FnOnce(&Connection, &storage::Verified) -> Result<(u32, bool)>,
) -> Result<ReplyReport> {
    with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Write,
        |db, schema, verified, recheck| {
            ready(schema)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (number, changed) = change(&tx, verified)?;
            let report = load(&tx, number)?;
            if changed {
                recheck()?;
                commit_checkpoint(tx, checkpoint)?;
            }
            Ok(report)
        },
    )
    .map(|(report, _)| report)
}

fn valid_address(address: &str) -> bool {
    address.len() <= 254
        && address.split_once('@').is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty() && !domain.contains('@'))
        && !address.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';' | ':' | '(' | ')' | '"' | '\\' | '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn observe(verified: &storage::Verified, path: &Path) -> Result<ReplyDocument> {
    let (path, size, sha256) = work::observe(verified, path)?;
    Ok(ReplyDocument { path, size, sha256 })
}

/// Read one explicit UTF-8 reply body without following links.
pub fn read_reply_text(path: &Path) -> Result<String> {
    let file = storage::explicit_file(path, None).ok_or(IndexError::InvalidReplyTextFile)?;
    let mut text = String::new();
    file.take(REPLY_TEXT_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| IndexError::InvalidReplyTextFile)?;
    if text.len() > REPLY_TEXT_LIMIT {
        return Err(IndexError::InvalidReplyTextFile);
    }
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok(text)
}

/// Record a proposed reply to a work item, reading the selected archive files (if any).
pub fn draft_reply(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    work_number: u32,
    draft: ReplyDraft<'_>,
) -> Result<ReplyReport> {
    if !(1..=COUNT_LIMIT).contains(&draft.recipients.len())
        || draft.files.len() > COUNT_LIMIT
        || draft
            .recipients
            .iter()
            .any(|address| !valid_address(address))
        || draft.subject.trim().is_empty()
        || draft.subject.len() > 1024
        || draft.subject.contains(['\n', '\r', '\0'])
        || draft.text.len() > REPLY_TEXT_LIMIT
        || draft.text.trim().is_empty()
    {
        return Err(IndexError::InvalidReplyDraft);
    }
    write(
        workspace,
        binding,
        state,
        "reply_draft_commit",
        |db, verified| {
            let version: u32 = db.query_row("SELECT version FROM work_versions WHERE number=? ORDER BY version DESC LIMIT 1", [work_number], |r| r.get(0)).optional()?.ok_or(IndexError::WorkNotFound)?;
            let mut seen = BTreeSet::new();
            let content = ReplyContent {
                recipients: draft.recipients.to_vec(),
                subject: draft.subject.into(),
                text: draft.text.into(),
                documents: draft
                    .files
                    .iter()
                    .filter(|path| seen.insert(path.as_os_str()))
                    .map(|path| {
                        observe(verified, path).map_err(|_| {
                            IndexError::ReplyDocumentUnavailable(
                                path.to_string_lossy().into_owned(),
                            )
                        })
                    })
                    .collect::<Result<_>>()?,
            };
            let content = serde_json::to_string(&content).map_err(|_| IndexError::Database)?;
            let number = db.query_one("INSERT INTO reply_drafts(work_number,work_version,content) VALUES (?,?,?) RETURNING number", (work_number, version, content), |r| r.get(0))?;
            Ok((number, true))
        },
    )
}

/// Approve the newest draft only, after reading its exact document bytes again.
pub fn approve_reply(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
) -> Result<ReplyReport> {
    write(
        workspace,
        binding,
        state,
        "reply_approve_commit",
        |db, verified| {
            let reply = load(db, number)?;
            if reply.approved_at.is_some() {
                return Ok((number, false));
            }
            if !reply.newest {
                return Err(IndexError::OlderReplyDraft);
            }
            for document in &reply.content.documents {
                let live = observe(verified, Path::new(&document.path))
                    .map_err(|_| IndexError::ReplyDocumentChanged(document.path.clone()))?;
                if live != *document {
                    return Err(IndexError::ReplyDocumentChanged(document.path.clone()));
                }
            }
            db.execute("INSERT INTO reply_approvals(number) VALUES (?)", [number])?;
            Ok((number, true))
        },
    )
}

fn address_set(addresses: &[String]) -> BTreeMap<String, &str> {
    addresses
        .iter()
        .map(|address| (address.to_lowercase(), address.as_str()))
        .collect()
}

fn address_difference(
    left: &BTreeMap<String, &str>,
    right: &BTreeMap<String, &str>,
) -> Vec<String> {
    left.iter()
        .filter(|(key, _)| !right.contains_key(*key))
        .map(|(_, address)| (*address).to_owned())
        .collect()
}

fn normalized_text(text: &str) -> String {
    let mut normalized = String::new();
    for word in text.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.extend(word.nfc());
    }
    normalized
}

fn contains_words(text: &str, approved: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || is_combining_mark(c);
    let starts_word = approved.chars().next().is_some_and(word);
    let ends_word = approved.chars().next_back().is_some_and(word);
    text.match_indices(approved).any(|(start, _)| {
        (!starts_word || !text[..start].chars().next_back().is_some_and(word))
            && (!ends_word
                || !text[start + approved.len()..]
                    .chars()
                    .next()
                    .is_some_and(word))
    })
}

fn compare(
    raw: &[u8],
    reply: &ReplyContent,
    imported: &mail_intake::ImportedMessage,
    path: String,
    bytes: MailBytes,
) -> Result<ReplyMessage> {
    if !imported.problems.is_empty() {
        return Err(IndexError::ReplyMessageIncomplete);
    }
    let message = mail::parse(raw).map_err(|_| IndexError::ReplyMessageIncomplete)?;
    let mut subjects = Vec::new();
    let mut to = Vec::new();
    let (mut from, mut bcc) = (Vec::new(), Vec::new());
    let (mut from_omitted, mut bcc_omitted) = (0, 0);
    let mut unreadable_bcc = false;
    let mut date = None;
    let mut bad_recipients = false;
    for header in message.headers().iter() {
        match header.name() {
            HeaderName::Subject => {
                subjects.push(header.value().as_text().unwrap_or_default().into())
            }
            HeaderName::To | HeaderName::Cc | HeaderName::Bcc | HeaderName::From => {
                if header.raw_value().iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let (list, mut omitted, unreadable) = match header.name() {
                    HeaderName::From => (&mut from, Some(&mut from_omitted), None),
                    HeaderName::Bcc => {
                        (&mut bcc, Some(&mut bcc_omitted), Some(&mut unreadable_bcc))
                    }
                    _ => (&mut to, None, Some(&mut bad_recipients)),
                };
                let parsed = header.parse_as(HeaderForm::Addresses);
                let mut bad = false;
                if let Some(addresses) = parsed.value().as_address() {
                    for mailbox in addresses.mailboxes() {
                        let address = mailbox.address().filter(|address| {
                            if unreadable.is_none() {
                                !address.is_empty()
                            } else {
                                valid_address(address)
                            }
                        });
                        if let Some(address) = address {
                            if let Some(omitted) = omitted.as_deref_mut()
                                && (list.len() >= COUNT_LIMIT || address.len() > 254)
                            {
                                *omitted += 1;
                            } else {
                                list.push(address.to_owned());
                            }
                        } else {
                            bad = true;
                        }
                    }
                } else {
                    bad = true;
                }
                if let Some(unreadable) = unreadable {
                    *unreadable |= bad;
                }
            }
            HeaderName::Date
                if date.is_none()
                    && header
                        .parse_as(HeaderForm::Date)
                        .value()
                        .as_datetime()
                        .is_some_and(|date| date.is_valid()) =>
            {
                date = header.value().as_text().map(str::to_owned);
            }
            _ => (),
        }
    }
    let approved = normalized_text(&reply.text);
    let mut plain_parts = Vec::new();
    let mail::ReplyParts {
        mut attachments,
        has_html,
        separate_html,
        signatures,
    } = mail::reply_parts(&message, |body| {
        let body = normalized_text(body);
        if !body.is_empty() {
            plain_parts.push(body);
        }
    })
    .map_err(|error| match error {
        mail::ReplyPartError::Incomplete => IndexError::ReplyMessageIncomplete,
        mail::ReplyPartError::UnreadableText => IndexError::ReplyTextUnreadable,
    })?;
    let text_check =
        if !separate_html && matches!(plain_parts.as_slice(), [body] if *body == approved) {
            Some(ReplyTextCheck::Exact)
        } else if plain_parts
            .iter()
            .any(|body| contains_words(body, &approved))
            || (plain_parts.len() > 1 && contains_words(&plain_parts.join(" "), &approved))
        {
            Some(ReplyTextCheck::WithOtherText)
        } else if plain_parts.is_empty() && has_html {
            Some(ReplyTextCheck::HtmlOnly)
        } else {
            None
        };

    let mut missing: Vec<_> = reply.documents.iter().collect();
    let mut extra_attachments = Vec::new();
    let mut unapproved_inline_images = 0;
    // Consume ordinary attachments first; an inline image only fills a missing document.
    attachments.sort_by_key(|part| part.inline);
    for part in attachments {
        if let Some(position) = missing
            .iter()
            .position(|doc| doc.size == part.bytes.size as i64 && doc.sha256 == part.bytes.sha256)
        {
            missing.remove(position);
        } else if part.inline {
            unapproved_inline_images += 1;
        } else {
            extra_attachments.push(ExtraAttachment {
                name: part.name.map(str::to_owned),
                size: part.bytes.size,
            });
        }
    }
    let expected = address_set(&reply.recipients);
    let actual = address_set(&to);
    let missing_recipients = address_difference(&expected, &actual);
    let extra_recipients = address_difference(&actual, &expected);
    let text_check = match text_check {
        Some(check)
            if missing.is_empty()
                && extra_attachments.is_empty()
                && missing_recipients.is_empty()
                && extra_recipients.is_empty()
                && !bad_recipients =>
        {
            check
        }
        _ => {
            return Err(IndexError::ReplyMismatch(Box::new(ReplyMismatch {
                missing_documents: missing
                    .into_iter()
                    .map(|document| document.path.clone())
                    .collect(),
                extra_attachments,
                missing_recipients,
                extra_recipients,
                unreadable_recipients: bad_recipients,
                text_check,
                approved_subject: reply.subject.clone(),
                message_subjects: subjects,
            })));
        }
    };
    Ok(ReplyMessage {
        path,
        bytes,
        subjects,
        from,
        from_omitted,
        bcc,
        bcc_omitted,
        unreadable_bcc,
        date,
        text_check,
        signatures,
        unapproved_inline_images,
    })
}

/// Record the selected completed import only if its live EML matches this approved reply.
pub fn mark_reply_sent(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
    path: &Path,
) -> Result<ReplyReport> {
    write(
        workspace,
        binding,
        state,
        "reply_sent_commit",
        |db, verified| {
            let reply = load(db, number)?;
            if reply.approved_at.is_none() {
                return Err(IndexError::ReplyNotApproved);
            }
            let (sequence, imported) =
                mail_intake::completed_at(db, path)?.ok_or(IndexError::ReplyImportNotFound)?;
            let message_path = Path::new(&imported.folder).join("message.eml");
            let (path, _, raw) = work::observe_file(verified, &message_path, |file, stat| {
                if stat.st_size != imported.size as i64 || imported.size > mail::FILE_LIMIT {
                    return None;
                }
                let mut raw = Vec::new();
                file.take(imported.size as u64 + 1)
                    .read_to_end(&mut raw)
                    .ok()?;
                Some(raw)
            })
            .map_err(|_| IndexError::ReplyMessageChanged)?;
            let bytes = MailBytes::of(&raw);
            if bytes.size != imported.size || bytes.sha256 != imported.sha256 {
                return Err(IndexError::ReplyMessageChanged);
            }
            let previous: Option<i64> = db
                .query_row(
                    "SELECT import_sequence FROM reply_sent WHERE number=?",
                    [number],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(previous) = previous {
                return if previous == sequence {
                    Ok((number, false))
                } else {
                    Err(IndexError::ReplyAlreadySent)
                };
            }
            if db
                .prepare("SELECT 1 FROM reply_sent WHERE import_sequence=?")?
                .exists([sequence])?
            {
                return Err(IndexError::ReplyMessageUsed);
            }
            let message = compare(&raw, &reply.content, &imported, path, bytes)?;
            let evidence = serde_json::to_string(&message).map_err(|_| IndexError::Database)?;
            db.execute(
                "INSERT INTO reply_sent(number,import_sequence,evidence) VALUES (?,?,?)",
                (number, sequence, evidence),
            )?;
            Ok((number, true))
        },
    )
}

/// Show the complete proposed reply, its approval and any matching sent evidence.
pub fn show_reply(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
) -> Result<ReplyReport> {
    with_store(workspace, binding, state, false, |db, schema, _| {
        ready(schema)?;
        load(db, number)
    })
}

/// List replies in recording order, optionally matching a literal case-insensitive substring.
pub fn list_replies(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    find: Option<&str>,
) -> Result<Vec<ReplySummary>> {
    with_store(workspace, binding, state, false, |db, schema, _| {
        ready(schema)?;
        summaries(db, None, find)
    })
}

pub(super) fn summaries(
    db: &Connection,
    work_number: Option<u32>,
    find: Option<&str>,
) -> Result<Vec<ReplySummary>> {
    let find = find.map(str::to_lowercase);
    let mut stmt = db.prepare(&format!(
        "{SELECT} WHERE (?1 IS NULL OR d.work_number=?1) ORDER BY d.number"
    ))?;
    let mut replies = Vec::new();
    for reply in stmt.query_map([work_number], row)? {
        let reply = reply?;
        let c = reply.content;
        if let Some(find) = &find
            && ![c.subject.as_str(), &c.text]
                .into_iter()
                .chain(c.recipients.iter().map(String::as_str))
                .chain(c.documents.iter().map(|doc| doc.path.as_str()))
                .any(|value| value.to_lowercase().contains(find))
        {
            continue;
        }
        let sent = reply.sent.as_ref().map(|sent| &sent.message);
        replies.push(ReplySummary {
            number: reply.number,
            work_number: reply.work_number,
            newest: reply.newest,
            state: reply.state,
            subject: c.subject,
            text_check: sent.map(|message| message.text_check),
            bcc_count: sent.map_or(0, |message| message.bcc.len() + message.bcc_omitted),
            unreadable_bcc: sent.is_some_and(|message| message.unreadable_bcc),
            unapproved_inline_images: sent.map(|message| message.unapproved_inline_images),
        });
    }
    Ok(replies)
}
