//! Digit queries can match a sequence of complete unicode61 tokens as one string.
use super::{IndexError, Result};
use rusqlite::{Connection, ffi};
use serde::Serialize;
use std::{
    ffi::{c_char, c_int, c_void},
    ptr, slice,
};

// Use the very tokenizer that builds the existing index, including its legacy
// case folding, combining marks, and default remove_diacritics behavior.
struct Tokenizer<'db> {
    _db: &'db Connection,
    methods: ffi::fts5_tokenizer,
    handle: *mut ffi::Fts5Tokenizer,
}

fn ok(code: c_int) -> Result<()> {
    (code == ffi::SQLITE_OK)
        .then_some(())
        .ok_or(IndexError::Database)
}

impl<'db> Tokenizer<'db> {
    fn new(db: &'db Connection, args: &mut [*const c_char]) -> Result<Self> {
        let mut api: *mut ffi::fts5_api = ptr::null_mut();
        let pointer = (&raw mut api).cast::<c_void>();
        db.query_row("SELECT fts5(?)", [(pointer, c"fts5_api_ptr")], |_| Ok(()))?;
        let mut methods = ffi::fts5_tokenizer {
            xCreate: None,
            xDelete: None,
            xTokenize: None,
        };
        let mut context = ptr::null_mut();
        let mut handle = ptr::null_mut();
        // SAFETY: fts5() initialized api through the bound pointer. Its methods
        // and context belong to this live connection and are used synchronously.
        unsafe {
            let find = api
                .as_ref()
                .and_then(|api| api.xFindTokenizer)
                .ok_or(IndexError::Database)?;
            ok(find(api, c"unicode61".as_ptr(), &mut context, &mut methods))?;
            let create = methods.xCreate.ok_or(IndexError::Database)?;
            if methods.xDelete.is_none() || methods.xTokenize.is_none() {
                return Err(IndexError::Database);
            }
            ok(create(
                context,
                args.as_mut_ptr(),
                args.len() as c_int,
                &mut handle,
            ))?;
        }
        Ok(Self {
            _db: db,
            methods,
            handle,
        })
    }

    fn tokens<F: FnMut(&[u8]) -> bool>(&mut self, text: &str, mut visit: F) -> Result<()> {
        unsafe extern "C" fn token<F: FnMut(&[u8]) -> bool>(
            context: *mut c_void,
            _: c_int,
            data: *const c_char,
            length: c_int,
            _: c_int,
            _: c_int,
        ) -> c_int {
            // SAFETY: the synchronous tokenizer call supplies the live closure
            // and keeps its token buffer valid for the duration of this callback.
            let visit = unsafe { &mut *context.cast::<F>() };
            let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), length as usize) };
            if visit(bytes) {
                ffi::SQLITE_OK
            } else {
                ffi::SQLITE_DONE
            }
        }
        let len = c_int::try_from(text.len()).map_err(|_| IndexError::Database)?;
        // SAFETY: this tokenizer owns the handle, and text and visit outlive the call.
        ok(unsafe {
            (self.methods.xTokenize.ok_or(IndexError::Database)?)(
                self.handle,
                (&raw mut visit).cast(),
                ffi::FTS5_TOKENIZE_DOCUMENT,
                text.as_ptr().cast(),
                len,
                Some(token::<F>),
            )
        })
    }
}

impl Drop for Tokenizer<'_> {
    fn drop(&mut self) {
        // SAFETY: xCreate gave this tokenizer exclusive ownership of the handle.
        unsafe { self.methods.xDelete.unwrap()(self.handle) };
    }
}

struct Phrase<'db> {
    tokenizer: Tokenizer<'db>,
    bytes: Vec<u8>,
    fallback: Vec<usize>,
    starts: Vec<usize>,
}

impl<'db> Phrase<'db> {
    fn new(db: &'db Connection, query: &str) -> Result<Option<Self>> {
        if !query.bytes().any(|b| b.is_ascii_digit()) {
            if !query.chars().any(char::is_numeric) {
                return Ok(None);
            }
            // is_numeric also includes fractions and Roman numerals; only decimal
            // digits should enable the extra matching.
            let mut digits = Tokenizer::new(db, &mut [c"categories".as_ptr(), c"Nd".as_ptr()])?;
            let mut digit = false;
            digits.tokens(query, |_| {
                digit = true;
                false
            })?;
            if !digit {
                return Ok(None);
            }
        }
        let mut tokenizer = Tokenizer::new(db, &mut [])?;
        let mut bytes = Vec::new();
        tokenizer.tokens(query, |token| {
            bytes.extend_from_slice(token);
            true
        })?;
        if bytes.is_empty() {
            return Ok(None);
        }
        // Knuth–Morris–Pratt prefix lengths keep repeated prefixes linear.
        let mut fallback = vec![0; bytes.len()];
        let mut prefix = 0;
        for (i, &b) in bytes.iter().enumerate().skip(1) {
            prefix = advance(&bytes, &fallback, prefix, b);
            fallback[i] = prefix;
        }
        let starts = vec![usize::MAX; bytes.len()];
        Ok(Some(Self {
            tokenizer,
            bytes,
            fallback,
            starts,
        }))
    }

    fn contains(&mut self, text: &str) -> Result<bool> {
        self.starts.fill(usize::MAX);
        let (mut offset, mut prefix, mut found) = (0, 0, false);
        let width = self.bytes.len();
        self.tokenizer.tokens(text, |token| {
            let start = offset;
            offset += token.len();
            if prefix == 0 && !token.starts_with(&self.bytes[..1]) {
                return true;
            }
            // A match ending at this token can only start within one needle-width.
            self.starts[start % width] = start;
            for (i, &b) in token.iter().enumerate() {
                prefix = advance(&self.bytes, &self.fallback, prefix, b);
                if prefix == width {
                    if i + 1 == token.len() {
                        let beginning = offset - width;
                        if self.starts[beginning % width] == beginning {
                            found = true;
                            return false;
                        }
                    }
                    prefix = self.fallback[width - 1];
                }
            }
            true
        })?;
        Ok(found)
    }
}

fn advance(bytes: &[u8], fallback: &[usize], mut prefix: usize, next: u8) -> usize {
    while prefix != 0 && next != bytes[prefix] {
        prefix = fallback[prefix - 1];
    }
    prefix + usize::from(next == bytes[prefix])
}

#[derive(Default, Serialize)]
struct Matches {
    paths: Vec<i64>,
    sidecars: Vec<i64>,
    documents: Vec<i64>,
}

fn text<'a>(row: &'a rusqlite::Row<'_>, col: usize) -> Result<&'a str> {
    row.get_ref(col)?.as_str().map_err(|_| IndexError::Database)
}

pub(super) fn matches(
    db: &Connection,
    version: u32,
    enriched: bool,
    query: &str,
) -> Result<Option<String>> {
    let Some(mut phrase) = Phrase::new(db, query)? else {
        return Ok(None);
    };
    let mut matched = Matches::default();
    let mut stmt =
        db.prepare("SELECT row_id, path, body FROM occurrences JOIN snapshot USING(row_id)")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if phrase.contains(text(row, 1)?)? {
            matched.paths.push(row.get(0)?);
        }
        if phrase.contains(text(row, 2)?)? {
            matched.sidecars.push(row.get(0)?);
        }
    }
    if enriched && version >= 14 {
        let mut stmt = db.prepare(
            "SELECT id, body FROM document_content c WHERE body!='' AND EXISTS
             (SELECT 1 FROM document_paths p WHERE p.size=c.size AND p.sha256=c.sha256)",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if phrase.contains(text(row, 1)?)? {
                matched.documents.push(row.get(0)?);
            }
        }
    }
    serde_json::to_string(&matched)
        .map(Some)
        .map_err(|_| IndexError::Database)
}
