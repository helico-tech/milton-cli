use super::{
    AttemptId, ExtractionAttempt, ExtractionRequest, Generation, IndexError, OccurrenceId, Result,
    extract_scan_tesseract,
};
use std::path::{Path, PathBuf};

// Cargo tracks changes and removal of option_env! inputs across incremental builds.
#[cfg(qualification_build)]
const DESCRIPTOR: Option<&str> = option_env!("MILTON_OCR_DESCRIPTOR");
#[cfg(not(qualification_build))]
const DESCRIPTOR: Option<&str> = None;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    root: PathBuf,
    engine_sha256: String,
    model_sha256: String,
}

fn pin(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Extract using only the fixed native profile and trusted build inputs.
pub fn extract_configured_scan(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    generation: &Generation,
    occurrence_id: &OccurrenceId,
    input_sha256: &str,
    prior_id: Option<&AttemptId>,
) -> Result<ExtractionAttempt> {
    use IndexError::ExtractionUnavailable;
    // Serde also accepts positional arrays for structs; pins must be named.
    let descriptor = DESCRIPTOR
        .filter(|s| s.trim_start().starts_with('{'))
        .ok_or(ExtractionUnavailable)?;
    let installation: Installation =
        serde_json::from_str(descriptor).map_err(|_| ExtractionUnavailable)?;
    let engine_sha256 = pin(&installation.engine_sha256).ok_or(ExtractionUnavailable)?;
    let model_sha256 = pin(&installation.model_sha256).ok_or(ExtractionUnavailable)?;
    let root = installation.root;
    if !root.is_absolute() {
        return Err(ExtractionUnavailable);
    }
    let canonical = root.canonicalize().map_err(|_| ExtractionUnavailable)?;
    if canonical.as_os_str() != root.as_os_str() {
        return Err(ExtractionUnavailable);
    }
    let dir = crate::storage::directory(&root, None).ok_or(ExtractionUnavailable)?;
    crate::index::private(&dir).map_err(|_| ExtractionUnavailable)?;
    let request = ExtractionRequest {
        generation,
        occurrence_id,
        input_sha256: pin(input_sha256).ok_or(IndexError::Source)?,
        executable: &root.join("bin/tesseract"),
        adapter_sha256: pin("edebcd091c3ace3a402eea5aa6a6c80cc6b6dd80bc3d3f9ea4785346f343b7c5")
            .unwrap(),
        engine_sha256,
        model_sha256,
        prior_id,
    };
    extract_scan_tesseract(workspace, binding, state, &request, &root.join("model"))
}
