use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

use encodify::base64;
use mail_parser::{
    Encoding, HeaderForm, HeaderName, Message, MessageParser, MessagePart, PartFlags, PartId,
    PartKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;

use crate::{baseline::hex, storage::explicit_file_if_present};

pub(crate) const FILE_LIMIT: usize = 50 * 1024 * 1024;
const PART_LIMIT: usize = 1024;
const DEPTH_LIMIT: usize = 16;
// The parser retains a separate decoded buffer for each encoded message.
const ENCODED_DEPTH_LIMIT: usize = 4;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MailInspection {
    pub file: MailBytes,
    pub headers: MailHeaders,
    pub has_text_body: bool,
    pub has_html_body: bool,
    pub parts: Vec<MailPart>,
    pub problems: Vec<MailProblem>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct MailHeaders {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: Vec<String>,
    pub date: Vec<String>,
    pub message_id: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MailBytes {
    pub size: usize,
    pub sha256: String,
}

impl MailBytes {
    pub(crate) fn of(bytes: &[u8]) -> Self {
        Self {
            size: bytes.len(),
            sha256: hex(&Sha256::digest(bytes)),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MailPart {
    pub position: Vec<usize>,
    pub name: Option<String>,
    pub content_type: Option<String>,
    pub disposition: MailDisposition,
    pub content_id: Option<String>,
    /// No digest is asserted for incomplete or ambiguously decoded parts.
    pub decoded: Option<MailBytes>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailDisposition {
    Inline,
    Attachment,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MailProblem {
    pub position: Vec<usize>,
    pub kind: MailProblemKind,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailProblemKind {
    UnterminatedMultipart,
    MissingDelimiter,
    UncertainSeparator,
    UncertainContainer,
    MissingHeaderSeparator,
    UnexpectedMultipartContent,
    RepeatedMimeHeader,
    UnparsedForward,
    DamagedForward,
    MalformedTransferEncoding,
    UnknownTransferEncoding,
}

impl std::fmt::Display for MailProblemKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnterminatedMultipart => "The multipart has no closing separator.",
            Self::MissingDelimiter => "The end of this part was not found.",
            Self::UncertainSeparator => "A multipart separator is not on a line of its own.",
            Self::UncertainContainer => {
                "The part that contains this one is damaged, so its bytes are uncertain."
            }
            Self::MissingHeaderSeparator => {
                "The headers are incomplete or not separated from the body."
            }
            Self::UnexpectedMultipartContent => {
                "Some parts may be outside the multipart separators."
            }
            Self::RepeatedMimeHeader => "A MIME header that must occur only once is repeated.",
            Self::UnparsedForward => "The forwarded message could not be read.",
            Self::DamagedForward => "The forwarded message contains damaged mail.",
            Self::MalformedTransferEncoding => "The transfer encoding is damaged.",
            Self::UnknownTransferEncoding => "The transfer encoding is not recognized.",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailError {
    InvalidFile,
    NotMessage,
    SizeLimit,
    PartLimit,
    DepthLimit,
    HeaderLimit,
}

impl MailError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidFile => "mail_invalid_file",
            Self::NotMessage => "not_mail_message",
            Self::SizeLimit => "mail_size_limit",
            Self::PartLimit => "mail_part_limit",
            Self::DepthLimit => "mail_depth_limit",
            Self::HeaderLimit => "mail_header_limit",
        }
    }
}

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidFile => "Cannot read this mail file. Check that the file exists and use its physical path, with no symlinks, to a readable regular file with one link.",
            Self::NotMessage => "This file does not have recognizable mail headers. Export one complete EML message and try again.",
            Self::SizeLimit => "The mail file exceeds 50 MiB.",
            Self::PartLimit => "The mail message exceeds 1024 MIME parts.",
            Self::DepthLimit => "The mail message exceeds the nesting limit (16 containers or 4 transfer-encoded messages).",
            Self::HeaderLimit => "The mail message exceeds the parser's header limits.",
        })
    }
}

impl std::error::Error for MailError {}

/// Inspect one explicit, single-link regular EML file without following symlinks.
/// Reports metadata and byte evidence only. Positions are one-based from the
/// root ([1]), including multipart containers and the root of each nested message.
pub fn inspect_mail(path: &Path) -> Result<MailInspection, MailError> {
    let raw = read_mail(path, None)?.ok_or(MailError::InvalidFile)?;
    inspect_bytes(&raw, &mut |_, _, _| {})
}

pub(crate) fn read_mail(path: &Path, exclude: Option<&File>) -> Result<Option<Vec<u8>>, MailError> {
    let Some(file) = explicit_file_if_present(path, exclude).map_err(|_| MailError::InvalidFile)?
    else {
        return Ok(None);
    };
    if file.metadata().map_err(|_| MailError::InvalidFile)?.len() > FILE_LIMIT as u64 {
        return Err(MailError::SizeLimit);
    }
    let mut raw = Vec::new();
    file.take(FILE_LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| MailError::InvalidFile)?;
    if raw.len() > FILE_LIMIT {
        return Err(MailError::SizeLimit);
    }

    Ok(Some(raw))
}

pub(crate) enum Separation {
    File,
    InlineImage,
    Embedded,
}

fn forwarded(part: &MessagePart<'_>) -> bool {
    part.is_message()
        || part.is_content_type("message", "rfc822")
        || part.is_content_type("message", "global")
}

fn separation(part: &MessagePart<'_>, container: bool) -> Separation {
    if container {
        return Separation::Embedded;
    }
    let disposition = part.content_disposition();
    // Some mail programs give ordinary attachments a Content-ID too.
    if disposition.as_ref().is_some_and(|d| d.is_attachment()) {
        return Separation::File;
    }
    if part
        .content_type()
        .is_some_and(|ty| ty.ctype().eq_ignore_ascii_case("image"))
        && (disposition.as_ref().is_some_and(|d| d.is_inline()) || part.content_id().is_some())
    {
        Separation::InlineImage
    } else if part
        .attachment_name()
        .is_some_and(|name| !name.trim().is_empty())
    {
        Separation::File
    } else {
        Separation::Embedded
    }
}

pub(crate) fn inspect_bytes(
    raw: &[u8],
    intake: &mut impl FnMut(&[usize], &[u8], Separation),
) -> Result<MailInspection, MailError> {
    let message = parse(raw)?;
    Ok(inspect_message(raw, &message, intake))
}

pub(crate) fn parse(raw: &[u8]) -> Result<Message<'_>, MailError> {
    if raw.len() > FILE_LIMIT {
        return Err(MailError::SizeLimit);
    }
    use HeaderName::{Cc, Date, From, MessageId, Subject, To};
    let mut parser = MessageParser::new()
        .max_parts(PART_LIMIT + 1)
        .max_depth(DEPTH_LIMIT)
        .max_encoded_nesting(ENCODED_DEPTH_LIMIT);
    for name in [From, To, Cc, Subject, Date, MessageId] {
        parser = parser.header(name, HeaderForm::Text);
    }
    let message = parser.parse(raw).ok_or(MailError::NotMessage)?;
    // The parser uses one flag for both bounds. An extra slot lets us tell them apart.
    if message.parts().len() > PART_LIMIT {
        return Err(MailError::PartLimit);
    }
    for part in message.parts() {
        if part
            .flags()
            .intersects(PartFlags::LIMIT_REACHED | PartFlags::NESTING_LIMIT)
        {
            return Err(MailError::DepthLimit);
        }
        if part.flags().contains(PartFlags::HEADER_LIMIT) {
            return Err(MailError::HeaderLimit);
        }
    }

    let fields = message.headers();
    if fields.iter().next().is_none_or(|header| {
        header.offset_field() != 0 || HeaderName::parse(header.raw_name()).is_none()
    }) || !fields.iter().any(|header| !header.name().is_other())
    {
        return Err(MailError::NotMessage);
    }
    Ok(message)
}

fn inspect_message(
    raw: &[u8],
    message: &Message<'_>,
    intake: &mut impl FnMut(&[usize], &[u8], Separation),
) -> MailInspection {
    use HeaderName::{Cc, Date, From, MessageId, Subject, To};
    let mut report = MailInspection {
        file: MailBytes::of(raw),
        headers: MailHeaders::default(),
        has_text_body: false,
        has_html_body: false,
        parts: Vec::new(),
        problems: Vec::new(),
    };
    for field in message.headers().iter() {
        let values = match field.name() {
            From => &mut report.headers.from,
            To => &mut report.headers.to,
            Cc => &mut report.headers.cc,
            Subject => &mut report.headers.subject,
            Date => &mut report.headers.date,
            MessageId => &mut report.headers.message_id,
            _ => continue,
        };
        values.push(field.value().as_text().unwrap_or_default().into());
    }
    report.visit(message.root_part(), &mut vec![1], true, false, intake);
    report
}

impl MailInspection {
    fn visit(
        &mut self,
        part: MessagePart<'_>,
        position: &mut Vec<usize>,
        outer: bool,
        uncertain: bool,
        intake: &mut impl FnMut(&[usize], &[u8], Separation),
    ) {
        use MailProblemKind::*;
        let flags = part.flags();
        let ct = part.content_type();
        let media = ct.as_ref().map(|ct| ct.ctype());
        let multipart = media.is_some_and(|ty| ty.eq_ignore_ascii_case("multipart"));
        let forwarded = forwarded(&part);
        let first_problem = self.problems.len();
        let mut problem = |kind| {
            self.problems.push(MailProblem {
                position: position.clone(),
                kind,
            })
        };
        if uncertain {
            problem(UncertainContainer);
        }
        let (bad_separator, lost_parts) = multipart_damage(&part);
        let headers = part.headers();
        let repeated = [
            HeaderName::ContentType,
            HeaderName::ContentTransferEncoding,
            HeaderName::ContentDisposition,
        ]
        .into_iter()
        .any(|name| headers.all(name).nth(1).is_some());
        let decoded = if repeated {
            problem(RepeatedMimeHeader);
            None
        } else {
            if flags.contains(PartFlags::UNTERMINATED) || (multipart && !part.is_multipart()) {
                problem(UnterminatedMultipart);
            }
            // Container parts can run to the end of their parent without a parser flag.
            if flags.contains(PartFlags::MISSING_DELIMITER)
                || part.parent().is_some_and(|parent| {
                    parent.flags().contains(PartFlags::UNTERMINATED)
                        && part.offset_end() == parent.offset_end()
                })
            {
                problem(MissingDelimiter);
            }
            if bad_separator || flags.contains(PartFlags::FALLBACK_DELIMITER) {
                problem(UncertainSeparator);
            }
            if !intact_headers(&part) {
                problem(MissingHeaderSeparator);
            }
            if lost_parts {
                problem(UnexpectedMultipartContent);
            }
            if forwarded && part.nested().is_none() {
                problem(UnparsedForward);
            }
            decoded(&part, multipart).map_err(&mut problem).ok()
        };
        let name = part.attachment_name();
        let marked_attachment = part
            .content_disposition()
            .is_some_and(|d| d.ctype().eq_ignore_ascii_case("attachment"));
        let attachment = part.is_attachment() || marked_attachment;
        let inline = part.is_inline()
            || part
                .content_disposition()
                .is_some_and(|d| d.ctype().eq_ignore_ascii_case("inline"));
        let text = !attachment
            && !forwarded
            && part.in_text_body()
            && (ct.is_none() || part.is_content_type("text", "plain"));
        let html = !attachment && part.in_html_body() && matches!(part.kind(), PartKind::Html);
        if outer && !repeated {
            self.has_text_body |= text;
            self.has_html_body |= html;
        }
        let entry = self.parts.len();
        if repeated
            || forwarded
            || attachment
            || inline
            || name.is_some()
            || (!multipart && !text && !html)
        {
            let certain = decoded
                .as_deref()
                .filter(|_| self.problems.len() == first_problem);
            if let Some(bytes) = certain {
                intake(position, bytes, separation(&part, multipart || forwarded));
            }
            self.parts.push(MailPart {
                position: position.clone(),
                name: name.map(str::to_owned),
                content_type: ct.map(|ct| match ct.subtype() {
                    Some(subtype) => format!("{}/{subtype}", ct.ctype()),
                    None => ct.ctype().into(),
                }),
                disposition: if inline {
                    MailDisposition::Inline
                } else {
                    MailDisposition::Attachment
                },
                content_id: part.content_id().map(str::to_owned),
                decoded: certain.map(MailBytes::of),
            });
        }
        if decoded.is_none() {
            // Do not report descendants obtained from conflicting headers or a repaired decode.
            return;
        }
        drop(decoded);
        if let Some(nested) = part.nested() {
            // Decoding gives the nested message a clean end, even if its source was cut.
            let cut = part.encoding() != Encoding::None && self.problems.len() > first_problem;
            position.push(1);
            self.visit(
                nested.root_part(),
                position,
                false,
                uncertain || cut,
                intake,
            );
            position.pop();
            if self.problems.len() > first_problem && self.parts[entry].decoded.take().is_some() {
                self.problems.insert(
                    first_problem,
                    MailProblem {
                        position: position.clone(),
                        kind: DamagedForward,
                    },
                );
            }
        }
        for (index, child) in part.children().enumerate() {
            position.push(index + 1);
            self.visit(
                child,
                position,
                outer && !attachment,
                uncertain || bad_separator || flags.contains(PartFlags::FALLBACK_DELIMITER),
                intake,
            );
            position.pop();
        }
    }
}

pub(crate) struct ReplyAttachment<'a> {
    pub name: Option<&'a str>,
    pub bytes: MailBytes,
    pub inline: bool,
}

pub(crate) enum ReplyPartError {
    Incomplete,
    UnreadableText,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ReplySignature {
    pub name: Option<String>,
    pub size: usize,
}

#[derive(Default)]
pub(crate) struct ReplyParts<'a> {
    pub attachments: Vec<ReplyAttachment<'a>>,
    pub has_html: bool,
    pub separate_html: bool,
    pub signatures: Vec<ReplySignature>,
}

// Alternatives have a shared multipart/alternative ancestor but different immediate arms.
fn alternative_arms(mut part: MessagePart<'_>) -> impl Iterator<Item = (PartId, PartId)> {
    std::iter::from_fn(move || {
        while let Some(parent) = part.parent() {
            let child = part.id();
            part = parent;
            if parent.is_content_type("multipart", "alternative") {
                return Some((parent.id(), child));
            }
        }
        None
    })
}

fn alternate_of(part: MessagePart<'_>, arms: &BTreeSet<(PartId, PartId)>) -> bool {
    alternative_arms(part).any(|(parent, child)| {
        arms.range((parent, 0)..=(parent, PartId::MAX))
            .any(|&(_, other)| other != child)
    })
}

/// The top-level MIME tree does not include the contents of attached messages.
pub(crate) fn reply_parts<'a>(
    message: &'a Message<'_>,
    mut plain: impl FnMut(&str),
) -> Result<ReplyParts<'a>, ReplyPartError> {
    let mut reply = ReplyParts::default();
    let mut html = Vec::new();
    let mut plain_arms = BTreeSet::new();
    let mut opaque_end = 0;
    for part in message.root().parts() {
        if part.offset_header() < opaque_end {
            continue;
        }
        let signature_slot = part.parent().is_some_and(|parent| {
            parent.is_content_type("multipart", "signed")
                && parent
                    .children()
                    .nth(1)
                    .is_some_and(|child| child.id() == part.id())
        });
        if part.is_multipart() && !signature_slot {
            continue;
        }
        let is_html = part.is_content_type("text", "html");
        if is_html {
            html.push(part);
        }
        let kind = if signature_slot {
            // Even a container in the signature slot is one attachment, not body content.
            opaque_end = part.offset_end();
            Separation::File
        } else {
            separation(&part, false)
        };
        if matches!(kind, Separation::Embedded) {
            if part.in_text_body()
                && (part.content_type().is_none() || part.is_content_type("text", "plain"))
            {
                let (text, problems) = part.text_checked().ok_or(ReplyPartError::UnreadableText)?;
                if !problems.is_empty() {
                    return Err(ReplyPartError::UnreadableText);
                }
                if !text.trim().is_empty() {
                    plain_arms.extend(alternative_arms(part));
                }
                plain(&text);
                continue;
            }
            if is_html && part.in_html_body() {
                reply.has_html = true;
                continue;
            }
        }
        let name = part
            .attachment_name()
            .filter(|name| !name.trim().is_empty());
        let bytes = decoded(&part, part.is_multipart()).map_err(|_| ReplyPartError::Incomplete)?;
        if signature_slot
            && ["pkcs7-signature", "x-pkcs7-signature", "pgp-signature"]
                .iter()
                .any(|ty| part.is_content_type("application", ty))
        {
            reply.signatures.push(ReplySignature {
                name: name.map(str::to_owned),
                size: bytes.len(),
            });
        } else {
            reply.attachments.push(ReplyAttachment {
                name,
                bytes: MailBytes::of(&bytes),
                inline: matches!(kind, Separation::InlineImage),
            });
        }
    }
    reply.separate_html = html
        .into_iter()
        .any(|part| !alternate_of(part, &plain_arms));
    Ok(reply)
}

fn intact_headers(part: &MessagePart<'_>) -> bool {
    let mut end = part.offset_header();
    for header in part.headers().iter() {
        if header.offset_field() != end
            || HeaderName::parse(header.raw_name()).is_none()
            || !header.raw_value().ends_with(b"\n")
        {
            return false;
        }
        end = header.offset_end();
    }
    // For an empty child, the header block can end before the final field's CRLF.
    let tail = part
        .raw_headers()
        .get((end - part.offset_header()) as usize..)
        .unwrap_or_default();
    matches!(tail, b"" | b"\n" | b"\r\n")
}

/// Check the lines around the children of a multipart, not the children themselves.
/// Returns whether a separator shares its line, and whether parts may be lost.
fn multipart_damage(part: &MessagePart<'_>) -> (bool, bool) {
    let Some(boundary) = part
        .content_type()
        .filter(|ct| ct.ctype().eq_ignore_ascii_case("multipart"))
        .and_then(|ct| ct.attribute("boundary"))
        .filter(|b| !b.is_empty())
    else {
        return (false, false);
    };
    // The parser also accepts separators followed by other text.
    let after_boundary = |line| {
        <[u8]>::strip_prefix(line, b"--")?
            .strip_prefix(boundary.as_bytes())
            .filter(|rest| {
                rest.starts_with(b"--") || matches!(rest.first(), None | Some(b' ' | b'\t' | b'\r'))
            })
    };
    let raw = part.raw_body();
    let offset = |offset: u32| offset.saturating_sub(part.offset_body()) as usize;
    let (mut opened, mut closed) = (false, false);
    let (mut bad_separator, mut lost_parts) = (false, false);
    let mut start = 0;
    let gaps = part
        .children()
        .map(|child| (offset(child.offset_header()), offset(child.offset_end())))
        .chain([(raw.len(), raw.len())]);
    for (end, next) in gaps {
        let mut own_line = start == 0 || raw.get(start - 1) == Some(&b'\n');
        for line in raw
            .get(start..end)
            .unwrap_or_default()
            .split(|&b| b == b'\n')
        {
            // A part that ends within a line was cut by a guessed separator.
            bad_separator |= !own_line && !matches!(line, b"" | b"\r");
            if let Some(rest) = after_boundary(line) {
                let rest = rest.strip_suffix(b"\r").unwrap_or(rest);
                let text = rest.strip_prefix(b"--").unwrap_or(rest);
                bad_separator |= !text.iter().all(|b| matches!(b, b' ' | b'\t'));
                lost_parts |= closed;
                opened = true;
                closed |= rest.starts_with(b"--");
            } else if !opened || closed {
                lost_parts |= line
                    .get(..8)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"Content-"));
            }
            own_line = true;
        }
        start = next;
    }
    (bad_separator, lost_parts)
}

fn decoded<'a>(part: &MessagePart<'a>, multipart: bool) -> Result<Cow<'a, [u8]>, MailProblemKind> {
    use MailProblemKind::{MalformedTransferEncoding, UnknownTransferEncoding};
    if !part.has_known_transfer_encoding() {
        return Err(UnknownTransferEncoding);
    }
    let raw = part.raw_body();
    match part.encoding() {
        Encoding::None => Ok(Cow::Borrowed(raw)),
        _ if multipart => Err(MalformedTransferEncoding),
        Encoding::Base64 => {
            // mail-parser uses lenient MIME base64 (even for decoded_checked).
            // Ignore only MIME whitespace, then require canonical padding and tail bits.
            let is_space = |b| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
            let bytes = if raw.iter().copied().any(is_space) {
                Cow::Owned(raw.iter().copied().filter(|&b| !is_space(b)).collect())
            } else {
                Cow::Borrowed(raw)
            };
            base64::STANDARD
                .decode(bytes)
                .map(Cow::Owned)
                .map_err(|_| MalformedTransferEncoding)
        }
        Encoding::QuotedPrintable => {
            // The decoder strips transport padding but also accepts a dangling soft break.
            let final_line = raw
                .strip_suffix(b"\n")
                .unwrap_or(raw)
                .rsplit(|&b| b == b'\n')
                .next()
                .unwrap_or_default();
            if final_line.trim_ascii_end().ends_with(b"=")
                || raw.split_inclusive(|&b| b == b'\n').any(|line| {
                    let line = line
                        .strip_suffix(b"\r\n")
                        .or_else(|| line.strip_suffix(b"\n"))
                        .unwrap_or(line);
                    !line.iter().all(|b| matches!(b, b'\t' | b' '..=b'~'))
                })
            {
                return Err(MalformedTransferEncoding);
            }
            let (bytes, problems) = part.decoded_checked();
            if problems.is_empty() {
                Ok(bytes)
            } else {
                Err(MalformedTransferEncoding)
            }
        }
    }
}
