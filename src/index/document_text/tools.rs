use crate::{IndexError, adapter};
use std::{env, ffi::OsString, path::Path, process::Command, time::Duration};

use super::Outcome;

pub(super) const INPUT_LIMIT: i64 = 128 * 1024 * 1024;
const TEXT_LIMIT: usize = 16 * 1024 * 1024;
const IMAGE_LIMIT: usize = 64 * 1024 * 1024;
const RECOGNITION_PAGES: usize = 500;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

type Reason = &'static str;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Pdf,
    Image,
}

impl Format {
    pub(super) fn detect(header: &[u8]) -> Option<Self> {
        if header.starts_with(b"%PDF-") {
            Some(Self::Pdf)
        } else if [PNG, b"\xff\xd8\xff", b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
            .iter()
            .any(|magic| header.starts_with(magic))
        {
            Some(Self::Image)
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
            !languages
                .split('+')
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
    ) -> Result<Vec<u8>, Reason> {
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
            stderr: 64 * 1024,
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
            Err(adapter::AdapterError::Timeout) => Err("timed_out"),
            Err(adapter::AdapterError::StdoutLimit) => Err("output_limit"),
            _ => Err(tool.failure()),
        }
    }

    fn ocr(&self, input: &[u8], languages: &str, pages: u64) -> Result<String, Reason> {
        let bytes = self.run(
            Tool::Ocr,
            &["stdin", "stdout", "-l", languages, "--psm", "1"],
            input,
            TEXT_LIMIT,
            120 * pages,
        )?;
        clean(bytes, Tool::Ocr)
    }

    pub(super) fn read(&self, format: Format, input: &[u8], languages: &str) -> Outcome {
        let mut pages = Vec::new();
        let mut used_ocr = format == Format::Image;
        let text = match format {
            Format::Image => image_pages(input)
                .and_then(|pages| self.ocr(input, languages, pages))
                .and_then(|text| {
                    let images = page_texts(&text);
                    if images.clone().count() > RECOGNITION_PAGES {
                        return Err("too_many_pages");
                    }
                    let mut body = String::new();
                    for (i, page) in images.enumerate() {
                        pages.push(i + 1);
                        append(&mut body, i, page, "")?;
                    }
                    Ok(body)
                }),
            Format::Pdf => (|| {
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
                        .take(40)
                        .count()
                        < 40
                };
                let all = page_texts(&text);
                let count = all
                    .clone()
                    .filter(|page| scan(page))
                    .take(RECOGNITION_PAGES + 1)
                    .count();
                used_ocr = count != 0;
                if count > RECOGNITION_PAGES {
                    return Err("too_many_pages");
                }
                let mut body = String::new();
                for (i, page) in all.enumerate() {
                    if scan(page) {
                        let number = (i + 1).to_string();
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
                            120,
                        )?;
                        // Do not let an unexpected renderer result reach Tesseract as a file list.
                        if !image.starts_with(PNG) {
                            return Err("recognition_failed");
                        }
                        let recognized = self.ocr(&image, languages, 1)?;
                        pages.push(i + 1);
                        append(&mut body, i, page, &recognized)?;
                    } else {
                        append(&mut body, i, page, "")?;
                    }
                }
                Ok(body)
            })(),
        };
        Outcome {
            text,
            pages,
            used_ocr,
        }
    }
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
    for piece in [page_separator, direct, layer_separator, recognized] {
        if body.len() + piece.len() > TEXT_LIMIT {
            return Err("output_limit");
        }
        body.push_str(piece);
    }
    Ok(())
}
