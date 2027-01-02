use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub(super) fn query(text: &str) -> Option<String> {
    text.contains(|c: char| c.is_ascii_digit())
        .then(|| fold(text).0)
}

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
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        joined.push_str(word);
        boundaries.push(joined.len());
    }
    joined.make_ascii_lowercase();
    (joined, boundaries)
}

pub(super) fn contains(text: &str, query: &str) -> bool {
    let (text, boundaries) = fold(text);
    let mut from = 0;
    while let Some(next) = text[from..].find(query) {
        let start = from + next;
        if boundaries.binary_search(&start).is_ok()
            && boundaries.binary_search(&(start + query.len())).is_ok()
        {
            return true;
        }
        // Advance one character, not the whole query: matches can overlap.
        from = start + query.chars().next().unwrap().len_utf8();
    }
    false
}
