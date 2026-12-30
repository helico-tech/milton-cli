use crate::{Generation, OccurrenceId, baseline::hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Preview {
    pub input_revision: String,
    pub proposal: Option<CategoryProposal>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct CategoryProposal {
    pub category: String,
    pub generation: Generation,
    pub occurrence_id: OccurrenceId,
    pub sha256: String,
    pub revision: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PreviewError {
    InvalidContext,
    InvalidCandidate,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Context {
    version: u8,
    generation: String,
    occurrence_id: String,
    sha256: String,
    categories: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Candidate {
    Abstain {
        version: u8,
        none: bool,
    },
    Suggest {
        version: u8,
        category: String,
        generation: String,
        occurrence_id: String,
        sha256: String,
    },
}

fn object<T: serde::de::DeserializeOwned>(json: &str) -> Option<T> {
    // Serde also accepts positional arrays for structs.
    if json.len() > 512 || !json.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(json).ok()
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Check a synthetic Observed File and a candidate, each one JSON object ≤512 bytes.
/// Version 1 assigns a generation and occurrence_id (32 lowercase hex each),
/// sha256 (64 lowercase hex) and 1–8 strictly sorted categories (1–32 ASCII
/// lowercase letters). Return `{"version":1,"none":true}` or repeat version,
/// generation, occurrence_id and sha256 with one assigned `category`.
/// Revisions identify validated values, not JSON spelling, authenticity or approval.
pub fn preview_category(context: &str, candidate: &str) -> Result<Preview, PreviewError> {
    use PreviewError::*;
    let input: Context = object(context).ok_or(InvalidContext)?;
    if input.version != 1
        || !lower_hex(&input.generation, 32)
        || !lower_hex(&input.occurrence_id, 32)
        || !lower_hex(&input.sha256, 64)
        || !(1..=8).contains(&input.categories.len())
        || !input.categories.is_sorted_by(|a, b| a < b)
        || !input
            .categories
            .iter()
            .all(|s| (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase()))
    {
        return Err(InvalidContext);
    }
    let result: Candidate = object(candidate).ok_or(InvalidCandidate)?;
    let input_revision = hex(&Sha256::new()
        .chain_update(b"milton:observation:v1\0")
        .chain_update(serde_json::to_vec(&input).map_err(|_| InvalidContext)?)
        .finalize());
    let proposal = match result {
        Candidate::Abstain {
            version: 1,
            none: true,
        } => None,
        Candidate::Suggest {
            version: 1,
            category,
            generation,
            occurrence_id,
            sha256,
        } if generation == input.generation
            && occurrence_id == input.occurrence_id
            && sha256 == input.sha256
            && input.categories.contains(&category) =>
        {
            let revision = hex(&Sha256::new()
                .chain_update(b"milton:category:v1\0")
                .chain_update(&input_revision)
                .chain_update(&category)
                .finalize());
            Some(CategoryProposal {
                category,
                generation: Generation(generation),
                occurrence_id: OccurrenceId(occurrence_id),
                sha256,
                revision,
            })
        }
        _ => return Err(InvalidCandidate),
    };
    Ok(Preview {
        input_revision,
        proposal,
    })
}
