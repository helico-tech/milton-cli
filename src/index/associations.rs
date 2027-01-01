use super::{IndexError, Result, commit_verified, with_store};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};

pub(super) const MIGRATION: &str = "
    CREATE TABLE publication (
        id INTEGER PRIMARY KEY CHECK(id=1),
        generation TEXT NOT NULL DEFAULT (lower(hex(randomblob(16))))
            CHECK(length(generation)=32 AND generation NOT GLOB '*[^0-9a-f]*')
    ) STRICT;
    CREATE TABLE documents (
        document_id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
        generation TEXT NOT NULL,
        origin TEXT NOT NULL CHECK(origin='caller_assertion'),
        UNIQUE(document_id, generation)
    ) STRICT;
    CREATE TABLE representations (
        representation_id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
        document_id TEXT NOT NULL,
        generation TEXT NOT NULL,
        FOREIGN KEY(document_id, generation) REFERENCES documents(document_id, generation),
        UNIQUE(representation_id, generation)
    ) STRICT;
    CREATE TABLE observed_files (
        file_id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
        representation_id TEXT NOT NULL,
        generation TEXT NOT NULL,
        occurrence_id TEXT NOT NULL REFERENCES occurrences(occurrence_id),
        sidecar TEXT,
        FOREIGN KEY(representation_id, generation) REFERENCES representations(representation_id, generation),
        UNIQUE(generation, occurrence_id)
    ) STRICT;
    CREATE INDEX forms_by_document ON representations(document_id);
    CREATE INDEX files_by_form ON observed_files(representation_id);
    PRAGMA user_version=3;";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Generation(pub String);
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct OccurrenceId(pub String);
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DocumentId(pub String);
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct RepresentationId(pub String);
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FileId(pub String);

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Inspection {
    pub generation: Generation,
    pub occurrences: Vec<Occurrence>,
    pub assertions: Vec<DocumentAssertion>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Occurrence {
    pub occurrence_id: OccurrenceId,
    pub path: String,
    pub sidecar: Option<String>,
    pub file_id: Option<FileId>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DocumentAssertion {
    pub document_id: DocumentId,
    pub generation: Generation,
    pub origin: String,
    pub representations: Vec<Representation>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Representation {
    pub representation_id: RepresentationId,
    pub files: Vec<ObservedFile>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ObservedFile {
    pub file_id: FileId,
    pub occurrence_id: OccurrenceId,
    pub path: String,
    pub sidecar: Option<String>,
}

pub(super) fn generation(db: &Connection) -> Result<Generation> {
    Ok(Generation(db.query_one(
        "SELECT generation FROM publication",
        [],
        |r| r.get(0),
    )?))
}

/// Inspect published locations and historical evidence, never the live files.
pub fn inspect_index(workspace: &Path, binding: &Path, state: &Path) -> Result<Inspection> {
    with_store(workspace, binding, state, false, |db, version, _| {
        if version < 3 {
            return Err(IndexError::NotRefreshed);
        }
        let generation = generation(db)?;
        let mut stmt = db.prepare(
            "SELECT occurrences.occurrence_id, path, snapshot.sidecar, file_id
             FROM snapshot JOIN occurrences USING(row_id)
             LEFT JOIN observed_files AS f ON f.occurrence_id=occurrences.occurrence_id
                 AND f.generation=? ORDER BY path",
        )?;
        let occurrences = stmt
            .query_map([&generation.0], |r| {
                Ok(Occurrence {
                    occurrence_id: OccurrenceId(r.get(0)?),
                    path: r.get(1)?,
                    sidecar: r.get(2)?,
                    file_id: r.get::<_, Option<_>>(3)?.map(FileId),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Inspection {
            generation,
            occurrences,
            assertions: assertions(db, None)?,
        })
    })
}

// A location's path is permanent. Its sidecar is not: read the asserted pairing,
// never the current snapshot, even when the location is still present.
fn assertions(db: &Connection, selected: Option<&str>) -> Result<Vec<DocumentAssertion>> {
    let mut docs = db.prepare(
        "SELECT document_id, generation, origin FROM documents
        WHERE ?1 IS NULL OR document_id=?1 ORDER BY rowid",
    )?;
    let mut forms = db.prepare(
        "SELECT representation_id FROM representations WHERE document_id=? ORDER BY rowid",
    )?;
    let mut files = db.prepare(
        "SELECT file_id, occurrence_id, path, sidecar FROM observed_files
        JOIN occurrences USING(occurrence_id) WHERE representation_id=? ORDER BY path",
    )?;
    let mut history = Vec::new();
    let mut rows = docs.query([selected])?;
    while let Some(row) = rows.next()? {
        let document_id = DocumentId(row.get(0)?);
        let mut representations = Vec::new();
        let mut ids = forms.query([&document_id.0])?;
        while let Some(id) = ids.next()? {
            let representation_id = RepresentationId(id.get(0)?);
            let files: Vec<_> = files
                .query_map([&representation_id.0], |r| {
                    Ok(ObservedFile {
                        file_id: FileId(r.get(0)?),
                        occurrence_id: OccurrenceId(r.get(1)?),
                        path: r.get(2)?,
                        sidecar: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            if files.is_empty() {
                return Err(IndexError::Database);
            }
            representations.push(Representation {
                representation_id,
                files,
            });
        }
        if representations.is_empty() {
            return Err(IndexError::Database);
        }
        history.push(DocumentAssertion {
            document_id,
            generation: Generation(row.get(1)?),
            origin: row.get(2)?,
            representations,
        });
    }
    Ok(history)
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn insert_document(
    db: &rusqlite::Transaction<'_>,
    generation: &Generation,
    groups: &[Vec<OccurrenceId>],
) -> Result<String> {
    let doc: String = db.query_one(
        "INSERT INTO documents(generation, origin) VALUES (?, 'caller_assertion') RETURNING document_id",
        [&generation.0], |r| r.get(0),
    )?;
    let mut forms = db.prepare(
        "INSERT INTO representations(document_id, generation) VALUES (?, ?) RETURNING representation_id",
    )?;
    let mut files = db.prepare(
        "INSERT INTO observed_files(representation_id, generation, occurrence_id, sidecar)
         SELECT ?, ?, occurrence_id, sidecar FROM snapshot JOIN occurrences USING(row_id) WHERE occurrence_id=?",
    )?;
    for group in groups {
        let form: String = forms.query_one((&doc, &generation.0), |r| r.get(0))?;
        for id in group {
            if files.execute((&form, &generation.0, &id.0))? != 1 {
                return Err(IndexError::Database);
            }
        }
    }
    Ok(doc)
}

/// Record one caller assertion, or replay an identical grouping in this publication.
pub fn assert_document(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    expected: &Generation,
    groups: &[Vec<OccurrenceId>],
) -> Result<DocumentAssertion> {
    let mut seen = BTreeSet::new();
    if !valid_id(&expected.0)
        || groups.is_empty()
        || groups
            .iter()
            .any(|g| g.is_empty() || g.iter().any(|id| !valid_id(&id.0) || !seen.insert(id)))
    {
        return Err(IndexError::InvalidAssertion);
    }
    with_store(workspace, binding, state, true, |db, version, verified| {
        if version < 3 {
            return Err(IndexError::NotRefreshed);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if generation(&tx)? != *expected {
            return Err(IndexError::StaleGeneration);
        }
        // Check presence before conflict. Any overlap identifies the only possible
        // replay candidate; an exact grouping comparison rules out all others.
        let mut overlap = None;
        {
            let mut lookup = tx.prepare(
                "SELECT document_id FROM snapshot JOIN occurrences USING(row_id)
                 LEFT JOIN observed_files AS f ON f.occurrence_id=occurrences.occurrence_id AND f.generation=?
                 LEFT JOIN representations USING(representation_id, generation)
                 WHERE occurrences.occurrence_id=?",
            )?;
            for id in seen {
                let mut rows = lookup.query((&expected.0, &id.0))?;
                let row = rows.next()?.ok_or(IndexError::OccurrenceNotPresent)?;
                if let Some(doc) = row.get::<_, Option<String>>(0)? {
                    overlap = Some(doc);
                }
            }
        }
        let document = if let Some(doc) = overlap {
            let saved = assertions(&tx, Some(&doc))?
                .pop()
                .ok_or(IndexError::Database)?;
            let requested: BTreeSet<BTreeSet<_>> =
                groups.iter().map(|g| g.iter().collect()).collect();
            let recorded: BTreeSet<BTreeSet<_>> = saved
                .representations
                .iter()
                .map(|r| r.files.iter().map(|f| &f.occurrence_id).collect())
                .collect();
            if requested != recorded {
                return Err(IndexError::AssertionConflict);
            }
            saved
        } else {
            let doc = insert_document(&tx, expected, groups)?;
            assertions(&tx, Some(&doc))?
                .pop()
                .ok_or(IndexError::Database)?
        };
        commit_verified(tx, workspace, binding, verified)?;
        Ok(document)
    })
}
