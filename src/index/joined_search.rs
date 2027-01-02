use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

// Unicode 17 decimal digit blocks (Nd), excluding ASCII. is_numeric also includes fractions.
const DECIMAL_ZEROES: &[u32] = &[
    0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6,
    0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50,
    0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x10d40, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0,
    0x11650, 0x116c0, 0x116d0, 0x116da, 0x11730, 0x118e0, 0x11950, 0x11bf0, 0x11c50, 0x11d50,
    0x11da0, 0x11de0, 0x11f50, 0x16130, 0x16a60, 0x16ac0, 0x16b50, 0x16d70, 0x1ccf0, 0x1d7ce,
    0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e5f1, 0x1e950, 0x1fbf0,
];

pub(super) fn query(text: &str) -> Option<String> {
    text.chars()
        .any(|c| {
            c.is_ascii_digit()
                || c.is_numeric()
                    && DECIMAL_ZEROES
                        .iter()
                        .any(|&zero| (zero..zero + 10).contains(&(c as u32)))
        })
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
