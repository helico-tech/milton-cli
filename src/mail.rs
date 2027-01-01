use std::borrow::Cow;
use std::io::Read;
use std::path::Path;

use encodify::base64;
use mail_parser::{
    Encoding, HeaderForm, HeaderName, MessageParser, MessagePart, PartFlags, PartKind,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{baseline::hex, storage::explicit_file};

const FILE_LIMIT: u64 = 50 * 1024 * 1024;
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

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MailBytes {
    pub size: usize,
    pub sha256: String,
}

impl MailBytes {
    fn of(bytes: &[u8]) -> Self {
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
    /// No digest is asserted when transfer decoding is unreliable.
    pub decoded: Option<MailBytes>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailDisposition {
    Inline,
    Attachment,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MailProblem {
    pub position: Vec<usize>,
    pub kind: MailProblemKind,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailProblemKind {
    UnterminatedMultipart,
    MissingDelimiter,
    FallbackDelimiter,
    MissingHeaderSeparator,
    UnparsedForward,
    MalformedTransferEncoding,
    UnknownTransferEncoding,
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
            Self::InvalidFile => "Cannot read an explicit single-link regular mail file without symlinks.",
            Self::NotMessage => "The file does not start with a mail header.",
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
    let file = explicit_file(path, None).ok_or(MailError::InvalidFile)?;
    if file.metadata().map_err(|_| MailError::InvalidFile)?.len() > FILE_LIMIT {
        return Err(MailError::SizeLimit);
    }
    let mut raw = Vec::new();
    file.take(FILE_LIMIT + 1)
        .read_to_end(&mut raw)
        .map_err(|_| MailError::InvalidFile)?;
    if raw.len() as u64 > FILE_LIMIT {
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
    let message = parser.parse(&raw).ok_or(MailError::NotMessage)?;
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

    let mut fields = message.headers().iter().peekable();
    if fields
        .peek()
        .is_none_or(|header| header.offset_field() != 0)
    {
        return Err(MailError::NotMessage);
    }
    let mut report = MailInspection {
        file: MailBytes::of(&raw),
        headers: MailHeaders::default(),
        has_text_body: false,
        has_html_body: false,
        parts: Vec::new(),
        problems: Vec::new(),
    };
    for field in fields {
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
    report.visit(message.root_part(), &mut vec![1], true);
    Ok(report)
}

impl MailInspection {
    fn visit(&mut self, part: MessagePart<'_>, position: &mut Vec<usize>, outer: bool) {
        use MailProblemKind::*;
        let flags = part.flags();
        let ct = part.content_type();
        let media = ct.as_ref().map(|ct| ct.ctype());
        let multipart = media.is_some_and(|ty| ty.eq_ignore_ascii_case("multipart"));
        let forwarded = part.is_message()
            || part.is_content_type("message", "rfc822")
            || part.is_content_type("message", "global");
        let mut problem = |kind| {
            self.problems.push(MailProblem {
                position: position.clone(),
                kind,
            })
        };
        if flags.contains(PartFlags::UNTERMINATED) || (multipart && !part.is_multipart()) {
            problem(UnterminatedMultipart);
        }
        for (flag, kind) in [
            (PartFlags::MISSING_DELIMITER, MissingDelimiter),
            (PartFlags::FALLBACK_DELIMITER, FallbackDelimiter),
            (PartFlags::NO_BLANK_LINE, MissingHeaderSeparator),
        ] {
            if flags.contains(flag) {
                problem(kind);
            }
        }
        let decoded = decoded(&part, multipart).map_err(&mut problem);
        let name = part.attachment_name();
        let attachment = part.is_attachment()
            || part
                .content_disposition()
                .is_some_and(|d| d.ctype().eq_ignore_ascii_case("attachment"));
        let inline = part.is_inline()
            || part
                .content_disposition()
                .is_some_and(|d| d.ctype().eq_ignore_ascii_case("inline"));
        let text = !attachment
            && !forwarded
            && part.in_text_body()
            && (ct.is_none() || part.is_content_type("text", "plain"));
        let html = !attachment && part.in_html_body() && matches!(part.kind(), PartKind::Html);
        if outer {
            self.has_text_body |= text;
            self.has_html_body |= html;
        }
        if forwarded || attachment || inline || name.is_some() || (!multipart && !text && !html) {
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
                decoded: decoded.as_ref().ok().map(|bytes| MailBytes::of(bytes)),
            });
        }
        if decoded.is_err() {
            // Do not report descendants of a transfer-encoded container from a repaired decode.
            return;
        }
        drop(decoded);
        if let Some(nested) = part.nested() {
            position.push(1);
            self.visit(nested.root_part(), position, false);
            position.pop();
        } else if forwarded {
            self.problems.push(MailProblem {
                position: position.clone(),
                kind: UnparsedForward,
            });
        }
        for (index, child) in part.children().enumerate() {
            position.push(index + 1);
            self.visit(child, position, outer);
            position.pop();
        }
    }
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
            // The decoder accepts and drops a final '=' and literal trailing whitespace.
            if raw.ends_with(b"=\n")
                || raw.ends_with(b"=\r\n")
                || raw.ends_with(b"=")
                || raw.split_inclusive(|&b| b == b'\n').any(|line| {
                    let line = line
                        .strip_suffix(b"\r\n")
                        .or_else(|| line.strip_suffix(b"\n"))
                        .unwrap_or(line);
                    line.ends_with(b" ")
                        || line.ends_with(b"\t")
                        || !line.iter().all(|b| matches!(b, b'\t' | b' '..=b'~'))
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
