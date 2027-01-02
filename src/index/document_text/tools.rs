use crate::{IndexError, adapter};
use std::{env, ffi::OsString, path::Path, process::Command, time::Duration};

use super::Outcome;

pub(super) const INPUT_LIMIT: i64 = 128 * 1024 * 1024;
pub(super) const HEADER_LIMIT: usize = 1024;
const TEXT_LIMIT: usize = 16 * 1024 * 1024;
const IMAGE_LIMIT: usize = 64 * 1024 * 1024;
const RECOGNITION_PAGES: usize = 500;
const OCR_SECONDS: u64 = 120;
const FAILED_PAGES: usize = 3;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

type Reason = &'static str;

enum ToolError {
    Unavailable,
    Failed(Reason),
}

impl From<Reason> for ToolError {
    fn from(reason: Reason) -> Self {
        Self::Failed(reason)
    }
}

type ToolResult<T> = Result<T, ToolError>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Pdf,
    Image,
}

impl Format {
    pub(super) fn detect(header: &[u8]) -> Option<Self> {
        if [PNG, b"\xff\xd8\xff", b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
            .iter()
            .any(|magic| header.starts_with(magic))
        {
            Some(Self::Image)
        } else if header[..header.len().min(HEADER_LIMIT)]
            .windows(5)
            .any(|bytes| bytes == b"%PDF-")
        {
            Some(Self::Pdf)
        } else {
            None
        }
    }

    pub(super) fn expected(extension: &str) -> bool {
        matches!(extension, "pdf" | "png" | "jpg" | "jpeg" | "tif" | "tiff")
    }
}

#[derive(Clone, Copy)]
enum Tool {
    PdfText,
    PdfPage,
    Ocr,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Self::PdfText => "pdftotext",
            Self::PdfPage => "pdftoppm",
            Self::Ocr => "tesseract",
        }
    }

    fn failure(self) -> Reason {
        match self {
            Self::PdfText => "pdf_unreadable",
            Self::PdfPage | Self::Ocr => "recognition_failed",
        }
    }
}

pub(super) struct Tools {
    path: OsString,
    tessdata: Option<OsString>,
}

impl Tools {
    pub(super) fn check(pdf: bool, languages: &str) -> Result<Self, IndexError> {
        let error = IndexError::DocumentToolsUnavailable;
        let path = env::var_os("PATH").ok_or(error)?;
        // Resolve relative PATH entries before giving tools a different working directory.
        let cwd = env::current_dir().map_err(|_| IndexError::DocumentToolsUnavailable)?;
        let path = env::join_paths(env::split_paths(&path).map(|p| cwd.join(p)))
            .map_err(|_| IndexError::DocumentToolsUnavailable)?;
        let tools = Self {
            path,
            tessdata: env::var_os("TESSDATA_PREFIX")
                .map(|prefix| cwd.join(prefix).into_os_string()),
        };
        if pdf {
            for tool in [Tool::PdfText, Tool::PdfPage] {
                tools
                    .run(tool, &["-v"], &[], 64 * 1024, 5)
                    .map_err(|_| IndexError::DocumentToolsUnavailable)?;
            }
        }
        let list = tools
            .run(Tool::Ocr, &["--list-langs"], &[], 64 * 1024, 5)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        if list.is_none_or(|list| {
            !std::iter::once("osd")
                .chain(languages.split('+'))
                .all(|name| list.lines().any(|line| line.trim() == name))
        }) {
            return Err(IndexError::DocumentToolsUnavailable);
        }
        Ok(tools)
    }

    fn run(
        &self,
        tool: Tool,
        args: &[&str],
        input: &[u8],
        stdout: usize,
        seconds: u64,
    ) -> ToolResult<Vec<u8>> {
        let mut command = Command::new(tool.name());
        command
            .args(args)
            .current_dir(Path::new("/"))
            .env_clear()
            .env("PATH", &self.path)
            .env("LC_ALL", "C")
            .env("OMP_THREAD_LIMIT", "1");
        if matches!(tool, Tool::Ocr)
            && let Some(prefix) = &self.tessdata
        {
            command.env("TESSDATA_PREFIX", prefix);
        }
        let limits = adapter::Limits {
            input: INPUT_LIMIT as usize,
            stdout,
            stderr: None,
            time: Duration::from_secs(seconds),
        };
        // Stay in Milton's process group so a terminal interrupt reaches both.
        match adapter::run_bounded_bytes(command, input, &limits, &mut false, false) {
            // Poppler releases differ on the numeric exit code for -v.
            Ok((output, status))
                if status.success() || (args == ["-v"] && status.code().is_some()) =>
            {
                Ok(output)
            }
            Err(adapter::AdapterError::Invocation) => Err(ToolError::Unavailable),
            Err(adapter::AdapterError::Timeout) => Err("timed_out".into()),
            Err(adapter::AdapterError::StdoutLimit) => Err("output_limit".into()),
            _ => Err(tool.failure().into()),
        }
    }

    fn ocr(&self, input: &[u8], languages: &str, seconds: u64) -> ToolResult<String> {
        let bytes = self.run(
            Tool::Ocr,
            &["stdin", "stdout", "-l", languages, "--psm", "1"],
            input,
            TEXT_LIMIT,
            seconds,
        )?;
        Ok(clean(bytes, Tool::Ocr)?)
    }

    pub(super) fn read(
        &self,
        format: Format,
        input: &[u8],
        languages: &str,
    ) -> Result<Outcome, IndexError> {
        let result = match format {
            Format::Image => self.read_image(input, languages),
            Format::Pdf => self.read_pdf(input, languages),
        };
        match result {
            Ok(outcome) => Ok(outcome),
            Err(ToolError::Failed(reason)) => {
                let mut outcome = Outcome::failure(reason);
                outcome.used_ocr = format == Format::Image;
                Ok(outcome)
            }
            Err(ToolError::Unavailable) => Err(IndexError::DocumentToolsUnavailable),
        }
    }

    fn read_image(&self, input: &[u8], languages: &str) -> ToolResult<Outcome> {
        let text = self.ocr(input, languages, image_deadline(input)?)?;
        let mut outcome = Outcome {
            used_ocr: true,
            ..Outcome::default()
        };
        let images = page_texts(&text);
        if images.clone().count() > RECOGNITION_PAGES {
            return Err("too_many_pages".into());
        }
        let mut body = String::new();
        for (i, page) in images.enumerate() {
            outcome.pages.push(i + 1);
            append(&mut body, i, page, "")?;
        }
        outcome.text = Some(body);
        Ok(outcome)
    }

    fn read_pdf(&self, input: &[u8], languages: &str) -> ToolResult<Outcome> {
        let bytes = self.run(
            Tool::PdfText,
            &["-q", "-enc", "UTF-8", "-", "-"],
            input,
            TEXT_LIMIT,
            30,
        )?;
        let text = clean(bytes, Tool::PdfText)?;
        let scan = |page: &str| {
            page.chars()
                .filter(|c| c.is_alphanumeric())
                .take(200)
                .count()
                < 200
        };
        let mut outcome = Outcome::default();
        let mut body = String::new();
        let mut attempts = 0;
        let mut streak = 0;
        let mut output_full = false;
        for (index, page) in page_texts(&text).enumerate() {
            let number = index + 1;
            if scan(page) {
                outcome.used_ocr = true;
                let reason = if output_full {
                    "output_limit"
                } else if streak == FAILED_PAGES {
                    "recognition_failed"
                } else if attempts == RECOGNITION_PAGES {
                    "too_many_pages"
                } else {
                    attempts += 1;
                    match self
                        .pdf_page(input, number, languages)
                        .and_then(|recognized| Ok(append(&mut body, index, page, &recognized)?))
                    {
                        Ok(()) => {
                            outcome.pages.push(number);
                            streak = 0;
                            continue;
                        }
                        Err(ToolError::Failed(reason)) => {
                            streak += 1;
                            reason
                        }
                        Err(ToolError::Unavailable) => return Err(ToolError::Unavailable),
                    }
                };
                outcome
                    .issue
                    .get_or_insert_with(|| reason.into())
                    .pages
                    .push(number);
            } else if streak < FAILED_PAGES {
                // A direct-text page breaks a streak, but cannot restart stopped OCR.
                streak = 0;
            }
            if !output_full && let Err(reason) = append(&mut body, index, page, "") {
                outcome.issue.get_or_insert_with(|| reason.into());
                output_full = true;
            }
        }
        outcome.text = Some(body);
        Ok(outcome)
    }

    fn pdf_page(&self, input: &[u8], number: usize, languages: &str) -> ToolResult<String> {
        let number = number.to_string();
        let image = self.run(
            Tool::PdfPage,
            &[
                "-q",
                "-png",
                "-gray",
                "-f",
                &number,
                "-l",
                &number,
                "-scale-to",
                "3508",
                "-",
            ],
            input,
            IMAGE_LIMIT,
            OCR_SECONDS,
        )?;
        // Do not let an unexpected renderer result reach Tesseract as a file list.
        if !image.starts_with(PNG) {
            return Err("recognition_failed".into());
        }
        self.ocr(&image, languages, OCR_SECONDS)
    }
}

fn image_deadline(input: &[u8]) -> Result<u64, Reason> {
    Ok(OCR_SECONDS * image_pages(input)?)
}

#[cfg(test)]
#[test]
fn tiff_recognition_deadline_scales_with_the_number_of_pages() {
    assert_eq!(image_deadline(PNG), Ok(120));
    let two_page_tiff = b"MM\0*\0\0\0\x08\0\0\0\0\0\x0e\0\0\0\0\0\0";
    assert_eq!(image_deadline(two_page_tiff), Ok(240));
}

// Tesseract walks all the TIFF directories in a single call. Cap that chain
// before starting the tool, without decoding pixels or reading any tag values.
fn image_pages(input: &[u8]) -> Result<u64, Reason> {
    let (first, count_width, entry_width, pointer_width) = match input.get(..4) {
        Some(b"II*\0" | b"MM\0*") => (4, 2, 12, 4),
        Some(b"II+\0" | b"MM\0+") => (8, 8, 20, 8),
        _ => return Ok(1),
    };
    let bad = "recognition_failed";
    let little = input.starts_with(b"II");
    let number = |at: usize, width: usize| -> Option<usize> {
        let bytes = input.get(at..at.checked_add(width)?)?;
        let mut word = [0; 8];
        if little {
            word[..width].copy_from_slice(bytes);
            u64::from_le_bytes(word).try_into().ok()
        } else {
            word[8 - width..].copy_from_slice(bytes);
            u64::from_be_bytes(word).try_into().ok()
        }
    };
    if pointer_width == 8 && (number(4, 2) != Some(8) || number(6, 2) != Some(0)) {
        return Err(bad);
    }
    let mut directory = number(first, pointer_width)
        .filter(|&pointer| pointer >= first + pointer_width)
        .ok_or(bad)?;
    for page in 1..=RECOGNITION_PAGES as u64 {
        let count = number(directory, count_width).ok_or(bad)?;
        let next = count
            .checked_mul(entry_width)
            .and_then(|entries| count_width.checked_add(entries))
            .and_then(|skip| directory.checked_add(skip))
            .ok_or(bad)?;
        directory = number(next, pointer_width).ok_or(bad)?;
        if directory == 0 {
            return Ok(page);
        }
        if directory < first + pointer_width {
            return Err(bad);
        }
    }
    Err("too_many_pages")
}

fn clean(bytes: Vec<u8>, tool: Tool) -> Result<String, Reason> {
    let mut text = String::from_utf8(bytes).map_err(|_| tool.failure())?;
    text.retain(|c| c != '\0');
    if text.contains(['ﬀ', 'ﬁ', 'ﬂ', 'ﬃ', 'ﬄ', 'ﬅ', 'ﬆ']) {
        let mut plain = String::with_capacity(text.len());
        for c in text.chars() {
            plain.push_str(match c {
                'ﬀ' => "ff",
                'ﬁ' => "fi",
                'ﬂ' => "fl",
                'ﬃ' => "ffi",
                'ﬄ' => "ffl",
                'ﬅ' | 'ﬆ' => "st",
                _ => {
                    plain.push(c);
                    continue;
                }
            });
        }
        return Ok(plain);
    }
    Ok(text)
}

fn page_texts(text: &str) -> std::str::Split<'_, char> {
    text.strip_suffix('\x0c').unwrap_or(text).split('\x0c')
}

fn append(body: &mut String, i: usize, direct: &str, recognized: &str) -> Result<(), Reason> {
    let direct = direct.trim();
    let recognized = recognized.trim();
    let page_separator = if i == 0 { "" } else { "\n\n" };
    let layer_separator = if direct.is_empty() || recognized.is_empty() {
        ""
    } else {
        "\n"
    };
    let pieces = [page_separator, direct, layer_separator, recognized];
    if body.len() + pieces.iter().map(|piece| piece.len()).sum::<usize>() > TEXT_LIMIT {
        return Err("output_limit");
    }
    for piece in pieces {
        body.push_str(piece);
    }
    Ok(())
}
