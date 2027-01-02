use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

mod adapter;
pub use adapter::{AdapterError, run_text_adapter};
mod baseline;
pub use baseline::*;
mod doctor;
pub use doctor::*;
mod index;
pub use index::associations::*;
pub use index::document_text::{
    DocumentRead, DocumentReadFailure, DocumentText, read_document_text, read_documents,
};
pub use index::extraction::*;
pub use index::filing::*;
pub use index::intent::*;
pub use index::mail_intake::*;
pub use index::reply::*;
pub use index::scan::{VerifiedScan, verify_scan};
pub use index::work::*;
pub use index::{
    EnrichedSearchHit, ExtractionMatch, IndexError, IndexRecovery, IndexSearch, IndexStatus,
    SearchHit, index_status, init_index, rebuild_index, recover_index, refresh_index, search_index,
    search_index_report, search_index_with_extractions,
};
mod mail;
pub use mail::*;
mod preview;
pub use preview::{CategoryProposal, Preview, PreviewError, preview_category};
mod rules;
pub use rules::{
    RULE_CHILD_COMMAND, RuleChange, RuleDiff, RuleDiffError, RuleError, RulePreview,
    diff_rule_files, preview_rule, preview_rule_files, run_rule_child,
};
mod storage;
pub use storage::{VerificationError, verify_storage};
mod inventory;
pub use inventory::{Document, Inventory, inventory};

const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Deserialize, Serialize)]
pub struct Workspace {
    pub format_version: u32,
}

impl Workspace {
    /// Require an existing directory: never recreate a missing external mount.
    pub fn init(root: &Path) -> Result<Self> {
        let path = root.join("milton.toml");
        let workspace = Self {
            format_version: FORMAT_VERSION,
        };
        let config = toml::to_string(&workspace)?;
        let mut file = File::create_new(&path).with_context(|| {
            format!(
                "cannot create {} (use an existing directory without a workspace)",
                path.display()
            )
        })?;
        file.write_all(config.as_bytes())?;
        file.sync_all()?;
        Ok(workspace)
    }

    pub fn open(root: &Path) -> Result<Self> {
        let path = root.join("milton.toml");
        let config =
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let workspace: Self =
            toml::from_str(&config).with_context(|| format!("invalid {}", path.display()))?;
        workspace.validate()?;
        Ok(workspace)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.format_version == FORMAT_VERSION,
            "unsupported workspace format: {}",
            self.format_version
        );
        Ok(())
    }
}
