use super::{Fixture, fixture, snapshot};
use sha2::{Digest, Sha256};
const INPUT: &str = "c36378c647b32040ab718350dc450549ff4ef0e9e987522d9ce9ce2285a5bafa";
use milton::*;
use rusqlite::Connection;
use serde_json::json;

fn seeded() -> Fixture {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let raster = b"P5\n1 1\n255\n#";
    std::fs::write(w.join("archive/nota.pdf"), raster).unwrap();
    f.init().unwrap();
    refresh_index(w, b, s).unwrap();
    let view = inspect_index(w, b, s).unwrap();
    let generation = &view.generation.0;
    let occurrence = &view.occurrences[0].occurrence_id.0;
    let interrupted = "f".repeat(32);
    let failed = "b".repeat(32);
    let success = "a".repeat(32);
    // Seed independently of the library: no production API for declaring success.
    let db = Connection::open(f.db()).unwrap();
    for (id, prior, state, failure, text) in [
        (&interrupted, None, "started", None, None),
        (
            &failed,
            Some(&interrupted),
            "failed",
            Some("unavailable"),
            None,
        ),
        (
            &success,
            Some(&failed),
            "succeeded",
            None,
            Some("privatepixels"),
        ),
    ] {
        db.execute(
            "INSERT INTO extraction_attempts
            (attempt_id,prior_id,generation,occurrence_id,input_sha256,profile,
            expected_adapter,expected_engine,expected_model,observed_adapter,observed_engine,
            observed_model,delivered_sha256,status,failure,retained_text)
            VALUES (?1,?2,?3,?4,?5,'p5-stdin-utf8-v1',?6,?7,?8,?6,?7,
            CASE WHEN ?9='succeeded' THEN ?8 END, CASE WHEN ?9='succeeded' THEN ?5 END,?9,?10,?11)",
            (
                id,
                prior,
                generation,
                occurrence,
                &Sha256::digest(raster)[..],
                [2u8; 32],
                [3u8; 32],
                [4u8; 32],
                state,
                failure,
                text,
            ),
        )
        .unwrap();
    }
    f
}

#[test]
fn inspect_ordered_history_without_disclosing_text() {
    let f = seeded();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let view = inspect_index(w, b, s).unwrap();
    let generation = &view.generation.0;
    let occurrence = &view.occurrences[0].occurrence_id.0;
    let interrupted = "f".repeat(32);
    let failed = "b".repeat(32);
    let success = "a".repeat(32);
    let source = snapshot(w);
    let before = f.snapshot();
    let history = inspect_extraction_attempts(w, b, s).unwrap();
    let mut expected = json!({"attempt_id":interrupted,"prior_id":null,"generation":generation,
        "occurrence_id":occurrence,"input_sha256":INPUT,"profile":"p5-stdin-utf8-v1",
        "expected_adapter":"02".repeat(32),"expected_engine":"03".repeat(32),"expected_model":"04".repeat(32),
        "observed_adapter":"02".repeat(32),"observed_engine":"03".repeat(32),"observed_model":null,
        "delivered_sha256":null,"status":"started"});
    let first = expected.clone();
    expected["attempt_id"] = json!(failed);
    expected["prior_id"] = json!(interrupted);
    expected["status"] = json!("failed");
    expected["failure"] = json!("unavailable");
    let second = expected.clone();
    expected["attempt_id"] = json!(success);
    expected["prior_id"] = json!(failed);
    expected["observed_model"] = json!("04".repeat(32));
    expected["delivered_sha256"] = json!(INPUT);
    expected["status"] = json!("succeeded");
    expected.as_object_mut().unwrap().remove("failure");
    assert_eq!(json!(history), json!([first, second, expected]));
    for secret in ["privatepixels", "nota.pdf", "archive/"] {
        assert!(!format!("{history:?}").contains(secret));
    }
    assert_eq!(history, inspect_extraction_attempts(w, b, s).unwrap());
    assert_eq!(before, f.snapshot());
    rebuild_index(w, b, s).unwrap();
    assert_eq!(
        f.hits("privatepixels")[0]["extraction_match"]["attempt_id"],
        success
    );
    refresh_index(w, b, s).unwrap();
    assert_eq!(history, inspect_extraction_attempts(w, b, s).unwrap());
    assert!(f.hits("privatepixels").is_empty());
    assert_eq!(source, snapshot(w));
    let db = Connection::open(f.db()).unwrap();
    assert_eq!(
        db.query_one(
            "SELECT retained_text FROM extraction_attempts WHERE status='succeeded'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "privatepixels"
    );
}

#[test]
fn absent_occurrence_is_valid_only_for_historical_attempts() {
    let f = seeded();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let history = inspect_extraction_attempts(w, b, s).unwrap();
    std::fs::rename(w.join("archive/nota.pdf"), w.join("archive/replaced.pdf")).unwrap();
    refresh_index(w, b, s).unwrap();

    let before = f.snapshot();
    let current = inspect_index(w, b, s).unwrap();
    assert_ne!(current.generation, history[0].generation);
    assert_eq!(current.occurrences.len(), 1);
    assert_eq!(current.occurrences[0].path, "archive/replaced.pdf");
    assert_ne!(
        current.occurrences[0].occurrence_id,
        history[0].occurrence_id
    );
    assert_eq!(f.status().unwrap().schema_version, 14);
    assert_eq!(inspect_extraction_attempts(w, b, s).unwrap(), history);
    assert_eq!(f.snapshot(), before);

    let changed = Connection::open(f.db())
        .unwrap()
        .execute(
            "UPDATE extraction_attempts SET generation=(SELECT generation FROM publication)",
            [],
        )
        .unwrap();
    assert_eq!(changed, 3);
    let forged = f.snapshot();
    let status = f.status().map(|_| ());
    let inspection = inspect_extraction_attempts(w, b, s).map(|_| ());
    assert_eq!(f.snapshot(), forged);
    assert!(
        matches!(status, Err(IndexError::Database))
            && matches!(inspection, Err(IndexError::Database)),
        "status: {status:?}, inspection: {inspection:?}"
    );
}

#[test]
fn schema_six_preserves_history_and_ordinary_search_until_refresh() {
    let f = seeded();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let history = inspect_extraction_attempts(w, b, s).unwrap();
    let notes = f.hits("notes");
    assert_eq!(notes.len(), 1);
    Connection::open(f.db())
        .unwrap()
        .execute_batch("DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; DROP TABLE reply_sent; DROP TABLE reply_approvals; DROP TABLE reply_drafts; DROP TABLE work_evidence; DROP TABLE work_versions; DROP TABLE mail_imports; DROP TABLE filing_operations; DROP TABLE filing_approvals; DROP TABLE filing_plans; DROP TABLE extraction_terms; PRAGMA user_version=6")
        .unwrap();
    assert_eq!(inspect_extraction_attempts(w, b, s).unwrap(), history);
    let before = f.snapshot();
    assert_eq!(f.success("attempts", &[]), json!(history));
    assert_eq!(f.snapshot(), before);
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 6);
    assert_eq!(f.hits("notes"), notes);
    assert!(f.hits("privatepixels").is_empty());
    std::fs::write(w.join("archive/nota.pdf.md"), [0xff]).unwrap();
    assert!(refresh_index(w, b, s).is_err());
    assert_eq!(f.status().unwrap().schema_version, 6);
    std::fs::write(w.join("archive/nota.pdf.md"), "notes").unwrap();
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    assert_eq!(inspect_extraction_attempts(w, b, s).unwrap(), history);
    assert!(f.hits("privatepixels").is_empty());
}

#[test]
fn production_rejects_forged_schema_combinations_without_migrating() {
    for sql in [
        "PRAGMA user_version=4",
        "PRAGMA user_version=5",
        "PRAGMA user_version=6",
        "DROP TABLE extraction_terms",
        "DROP TABLE extraction_attempts",
        "DROP INDEX extraction_roots",
    ] {
        let f = seeded();
        Connection::open(f.db())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        f.rejected_at(&f.state, "invalid_index_database");
        let out = f.cli("search").arg("privatepixels").output().unwrap();
        assert!(!String::from_utf8_lossy(&out.stderr).contains("privatepixels"));
        super::error(out, "invalid_index_database");
    }
}

#[test]
fn malformed_attempts_fail_closed_without_exposing_diagnostics() {
    let f = seeded();
    let original = std::fs::read(f.db()).unwrap();
    for change in [
        "expected_model=zeroblob(32) WHERE sequence=2",
        "prior_id=attempt_id WHERE sequence=3",
        "input_sha256=zeroblob(32) WHERE sequence=2",
        "generation=lower(hex(randomblob(16))) WHERE sequence=2",
        "failure='private diagnostic' WHERE sequence=2",
        "delivered_sha256=input_sha256 WHERE sequence=2",
        "observed_model=NULL WHERE sequence=3",
        "retained_text=NULL WHERE sequence=3",
        "retained_text=CAST(x'ff' AS TEXT) WHERE sequence=3",
        "retained_text=hex(zeroblob(524289)) WHERE sequence=3",
        "retained_text='private' WHERE sequence=1",
        "profile='/private/command' WHERE sequence=1",
    ] {
        std::fs::write(f.db(), &original).unwrap();
        Connection::open(f.db())
            .unwrap()
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints=ON; UPDATE extraction_attempts SET {change}"
            ))
            .unwrap();
        let before = f.snapshot();
        assert!(
            matches!(
                inspect_extraction_attempts(&f.workspace, &f.binding, &f.state),
                Err(IndexError::Database)
            ),
            "{change}"
        );
        assert!(matches!(f.status(), Err(IndexError::Database)), "{change}");
        assert!(before == f.snapshot());
    }
}
