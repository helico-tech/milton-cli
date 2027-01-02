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

pub(crate) const INPUT_LIMIT: usize = 400 * 1024;
pub(crate) const TEXT_LIMIT: usize = 64 * 1024;
pub(crate) const CANDIDATE_LIMIT: usize = 512;
pub(crate) const CATEGORY_LIMIT: usize = 32;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Context {
    pub version: u8,
    pub generation: String,
    pub occurrence_id: String,
    pub sha256: String,
    pub categories: Vec<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Candidate {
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

fn object<T: serde::de::DeserializeOwned>(json: &str, limit: usize) -> Option<T> {
    // Serde also accepts positional arrays for structs.
    if json.len() > limit || !json.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(json).ok()
}

pub(crate) fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn parse_context(json: &str) -> Result<Context, PreviewError> {
    let input: Context = object(json, INPUT_LIMIT).ok_or(PreviewError::InvalidContext)?;
    input.validate()?;
    Ok(input)
}

pub(crate) fn valid_category(name: &str) -> bool {
    (1..=CATEGORY_LIMIT).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase())
}

pub(crate) fn valid_categories(categories: &[String]) -> bool {
    (1..=8).contains(&categories.len())
        && categories.is_sorted_by(|a, b| a < b)
        && categories.iter().all(|s| valid_category(s))
}

impl Context {
    pub(crate) fn validate(&self) -> Result<(), PreviewError> {
        let input = self;
        let invalid_version = match input.version {
            2 => input.text.is_none() || input.notes.is_some(),
            3 => false,
            _ => true,
        };
        if invalid_version
            || !(1..=255).contains(&input.name.len())
            || matches!(input.name.as_str(), "." | "..")
            || input.name.contains(['/', '\0'])
            || input.text.as_ref().map_or(0, String::len) + input.notes().len() > TEXT_LIMIT
            || !lower_hex(&input.generation, 32)
            || !lower_hex(&input.occurrence_id, 32)
            || !lower_hex(&input.sha256, 64)
            || !valid_categories(&input.categories)
        {
            return Err(PreviewError::InvalidContext);
        }
        Ok(())
    }

    pub(crate) fn notes(&self) -> &str {
        self.notes.as_deref().unwrap_or_default()
    }

    pub(crate) fn text(&self) -> &str {
        self.text.as_deref().unwrap_or_else(|| self.notes())
    }

    pub(crate) fn revision(&self) -> Result<String, PreviewError> {
        Ok(hex(&Sha256::new()
            .chain_update(if self.version == 2 {
                b"milton:observation:v2\0"
            } else {
                b"milton:observation:v3\0"
            })
            .chain_update(serde_json::to_vec(self).map_err(|_| PreviewError::InvalidContext)?)
            .finalize()))
    }
}

/// Check a synthetic Observed File (JSON ≤400 KiB) and candidate (JSON ≤512 bytes).
/// Version 2 assigns a generation and occurrence_id (32 lowercase hex each),
/// sha256 (64 lowercase hex), 1–8 strictly sorted categories (1–32 ASCII lowercase
/// letters), a file name (1–255 UTF-8 bytes) and text (≤64 KiB of UTF-8).
/// Version 3 adds optional `notes` and uses them as `text` if `text` is omitted.
/// Together, the two supplied strings may be up to 64 KiB of UTF-8.
/// Accept `{"version":2,"none":true}` (or version 3 for version 3 input), or
/// repeat version, generation, occurrence_id and sha256 with one assigned `category`.
/// Revisions identify validated values, not JSON spelling, authenticity or approval.
pub fn preview_category(context: &str, candidate: &str) -> Result<Preview, PreviewError> {
    parse_context(context)?.preview(candidate)
}

impl Context {
    pub(crate) fn preview(&self, candidate: &str) -> Result<Preview, PreviewError> {
        use PreviewError::*;
        let result: Candidate = object(candidate, CANDIDATE_LIMIT).ok_or(InvalidCandidate)?;
        let input_revision = self.revision()?;
        let proposal = match result {
            Candidate::Abstain {
                version,
                none: true,
            } if version == self.version => None,
            Candidate::Suggest {
                version,
                category,
                generation,
                occurrence_id,
                sha256,
            } if version == self.version
                && generation == self.generation
                && occurrence_id == self.occurrence_id
                && sha256 == self.sha256
                && self.categories.contains(&category) =>
            {
                let revision = hex(&Sha256::new()
                    .chain_update(if self.version == 2 {
                        b"milton:category:v2\0"
                    } else {
                        b"milton:category:v3\0"
                    })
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
}
