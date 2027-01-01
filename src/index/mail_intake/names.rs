use crate::MailInspection;
use mail_parser::DateTime;
use std::collections::BTreeSet;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

const LIMIT: usize = 180;
const SAFE_PUNCTUATION: &str = " .-_()[],'+&!#$%@=;€~{}§°‘’‚‛“”„‟‹›«»‐‑‒–—―−";

pub(super) fn layout(mail: &MailInspection) -> String {
    let subject = safe(
        mail.headers.subject.first().map_or("", String::as_str),
        "No subject",
    );
    let suffix = format!("{subject} ({})", &mail.file.sha256[..8]);
    if let [value] = mail.headers.date.as_slice()
        && let Some(date) = DateTime::parse_rfc822(value).filter(usable_date)
    {
        return format!(
            "mail/{:04}/{:04}-{:02}-{:02} {suffix}",
            date.year, date.year, date.month, date.day
        );
    }
    format!("mail/undated/{suffix}")
}

fn usable_date(date: &DateTime) -> bool {
    let year = date.year;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    date.is_valid()
        && date.day
            <= [
                31,
                28 + u8::from(leap),
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ][usize::from(date.month) - 1]
}

pub(super) fn component(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0'])
}

pub(super) fn key(name: &str) -> String {
    // By way of upper case, because filesystems that ignore case can treat `ß`, `ẞ` and `ss` as equal.
    name.to_lowercase()
        .to_uppercase()
        .to_lowercase()
        .nfc()
        .collect()
}

pub(super) fn attachment(name: &str) -> String {
    let mut name = safe(name, "attachment");
    if name.to_ascii_lowercase().ends_with(".md") {
        name.push_str(".txt");
    }
    name
}

pub(super) fn claim(name: &str, claimed: &mut BTreeSet<String>) -> String {
    if claimed.insert(key(name)) {
        return name.to_owned();
    }
    for number in 2.. {
        let candidate = fit(name, &format!(" ({number})"), LIMIT + 16);
        if claimed.insert(key(&candidate)) {
            return candidate;
        }
    }
    unreachable!()
}

fn safe(name: &str, fallback: &str) -> String {
    let name: String = name
        .chars()
        .filter_map(|ch| match ch {
            // Default-ignorable characters that would otherwise pass the letter/mark allowlist.
            '\u{034f}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{ffa0}'
            | '\u{e0100}'..='\u{e01ef}' => None,
            c if c.is_alphanumeric() || is_combining_mark(c) || SAFE_PUNCTUATION.contains(c) => {
                Some(c)
            }
            c if c.is_whitespace() => Some(' '),
            '/' | '\\' | ':' | '<' | '>' | '*' | '?' | '"' | '|' => Some('_'),
            _ => None,
        })
        .nfc()
        .collect();
    let name = name
        .trim_start_matches(|c| matches!(c, ' ' | '.') || is_combining_mark(c))
        .trim_end_matches([' ', '.']);
    if name.is_empty() {
        return fallback.into();
    }
    let mut name = fit(name, "", LIMIT);
    let base = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"]
            .into_iter()
            .filter_map(|prefix| base.strip_prefix(prefix))
            .any(|number| {
                matches!(
                    number,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
    if reserved {
        name = format!("_{}", fit(&name, "", LIMIT - 1));
    }
    name
}

fn fit(name: &str, suffix: &str, limit: usize) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at != 0 => name.split_at(at),
        _ => (name, ""),
    };
    let ext = &extension[..extension.floor_char_boundary(48)];
    let stem = &stem[..stem.floor_char_boundary(limit - ext.len() - suffix.len())];
    format!(
        "{}{suffix}{}",
        stem.trim_end_matches([' ', '.']),
        ext.trim_end_matches([' ', '.'])
    )
}
