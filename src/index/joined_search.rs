use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

// Shorter numbers would match far too much once spaces and punctuation are ignored.
const SHORTEST: usize = 4;

pub(super) fn query(text: &str) -> Option<String> {
    if !text.contains(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let joined = fold(text).0;
    (joined.chars().filter(|c| c.is_alphanumeric()).count() >= SHORTEST).then_some(joined)
}

/// Whether two digits are the cents of an amount, as in `2,50` or `12.847,50`. In a longer
/// number grouped with one mark, as in `06.12.34.56.78` or `1234.56.789`, they are not.
fn cents(before: &str, word: &str, after: &str) -> bool {
    let digit = |c: char| c.is_ascii_digit();
    let amount = |point: char| {
        before.strip_suffix(point).is_some_and(|rest| {
            rest.ends_with(digit)
                && !rest
                    .trim_end_matches(digit)
                    .strip_suffix(point)
                    .is_some_and(|rest| rest.ends_with(digit))
        })
    };
    word.len() == 2
        && word.chars().all(digit)
        && (amount(',') || amount('.'))
        && !after
            .strip_prefix([',', '.'])
            .is_some_and(|rest| rest.starts_with(digit))
}

/// Join all words, and remember where each one ends. Cents keep a point, so 250 is not 2,50.
fn fold(text: &str) -> (String, Vec<usize>) {
    let normalized;
    let text = if text.is_ascii() {
        text
    } else {
        normalized = text
            .nfd()
            .flat_map(char::to_lowercase)
            .filter(|&c| !is_combining_mark(c))
            .collect::<String>();
        &normalized
    };
    let (mut joined, mut boundaries) = (String::with_capacity(text.len()), vec![0]);
    let mut start = 0;
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let end = start + word.len();
        if !word.is_empty() {
            if cents(&text[..start], word, &text[end..]) {
                joined.push('.');
            }
            joined.push_str(word);
            boundaries.push(joined.len());
        }
        start = end + text[end..].chars().next().map_or(0, char::len_utf8);
    }
    joined.make_ascii_lowercase();
    (joined, boundaries)
}

pub(super) fn contains(text: &str, query: &str) -> bool {
    let (text, boundaries) = fold(text);
    boundaries.iter().any(|&start| {
        text[start..].starts_with(query) && boundaries.binary_search(&(start + query.len())).is_ok()
    })
}

#[cfg(test)]
#[test]
fn numbers_match_however_they_are_written_but_cents_stay_cents() {
    let found = |wanted: &str, text| query(wanted).is_some_and(|wanted| contains(text, &wanted));
    for (wanted, text) in [
        ("12847,50", "Totaal € 12.847,50 incl."),
        ("12847.50", "EUR 12,847.50."),
        ("12.847,50", "12847,50"),
        ("12847", "€ 12.847,50"),
        ("1250", "€ 1.250,-"),
        ("123456789", "BSN 1234.56.789"),
        ("0612345678", "06-12 34 56 78"),
        ("0612345678", "06.12.34.56.78"),
        ("0203456789", "(020) 345.67.89"),
        ("NL12ABCD0123456789", "NL12.ABCD.0123.4567.89"),
        ("20261231", "2026.12.31"),
    ] {
        assert!(found(wanted, text), "{wanted} in {text}");
    }
    for (wanted, text) in [
        ("€250", "€ 2,50"),
        ("1250", "€ 12,50"),
        ("1284750", "€ 12.847,50"),
        ("12847,50", "€ 12.847,60"),
        ("2847", "12.847,50"),
        ("12 3", "1 23"),
    ] {
        assert!(!found(wanted, text), "{wanted} in {text}");
    }
}
