use super::{Fixture, fixture, snapshot};
use milton::*;
use std::{fs, os::unix::fs::symlink};

#[test]
fn a_renamed_verified_root_cannot_borrow_pending_evidence() {
    let (f, baseline) = setup();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    prepare_sidecar_append(w, b, s, &request(&baseline)).unwrap();
    fs::rename(w.join("archive"), w.join("renamed")).unwrap();
    fs::write(
        w.join("milton.toml"),
        "format_version = 1\n[archive]\nroot='renamed'\n",
    )
    .unwrap();
    verify_storage(w, b).unwrap();
    let before = f.snapshot();
    assert!(inspect_pending_append(w, b, s).is_err());
    assert!(prepare_sidecar_append(w, b, s, &request(&baseline)).is_err());
    assert_eq!(f.snapshot(), before);
}

fn request(baseline: &Baseline) -> SidecarAppend<'_> {
    SidecarAppend {
        binding_sha256: &baseline.binding_sha256,
        archive_root: &baseline.archive_root,
        original: &baseline.files[0].path,
        original_sha256: &baseline.files[0].sha256,
        sidecar: &baseline.files[1].path,
        expected_sha256: &baseline.files[1].sha256,
        suffix: "\nreview only\n",
    }
}

fn setup() -> (Fixture, Baseline) {
    let f = fixture();
    f.init().unwrap();
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    let baseline = capture_baseline(&f.workspace, &f.binding).unwrap();
    (f, baseline)
}

#[test]
fn one_literal_append_is_pending_and_redacted_across_refresh_and_rebuild() {
    let (f, baseline) = setup();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let before = snapshot(w);
    let req = request(&baseline);
    let pending = prepare_sidecar_append(w, b, s, &req).unwrap();
    assert_eq!(pending.changeset_id.len(), 32);
    assert_eq!(pending.origin, "caller_request");
    assert_eq!(pending.binding_sha256, baseline.binding_sha256);
    assert_eq!(pending.archive_root, "archive");
    assert_eq!(pending.original, "archive/nota.pdf");
    assert_eq!(pending.original_sha256, baseline.files[0].sha256);
    assert_eq!(pending.sidecar, "archive/nota.pdf.md");
    assert_eq!(pending.expected_sha256, baseline.files[1].sha256);
    assert_eq!(
        pending.proposed_sha256,
        "fff6ed9b1d283b6961d1601e4ac72513b92d1bd17bdec5b2ae599b1199e49f1d"
    );
    let json = serde_json::to_string(&pending).unwrap();
    assert!(!json.contains("notes") && !json.contains("review"));
    let evidence = b.with_file_name("baseline.json");
    fs::write(&evidence, serde_json::to_vec(&baseline).unwrap()).unwrap();
    assert!(doctor(w, b, &evidence).unwrap().findings.is_empty());
    let view = inspect_index(w, b, s).unwrap();
    let occurrence = view.occurrences.into_iter().next().unwrap();
    let doc =
        assert_document(w, b, s, &view.generation, &[vec![occurrence.occurrence_id]]).unwrap();
    refresh_index(w, b, s).unwrap();
    rebuild_index(w, b, s).unwrap();
    assert_eq!(
        inspect_pending_append(w, b, s).unwrap().as_ref(),
        Some(&pending)
    );
    assert_eq!(inspect_index(w, b, s).unwrap().assertions, [doc]);
    assert_eq!(prepare_sidecar_append(w, b, s, &req).unwrap(), pending);
    assert!(search_index(w, b, s, "review").unwrap().is_empty());
    assert_eq!(snapshot(w), before);
}

#[test]
fn retries_recheck_the_live_pair_but_inspection_retains_recorded_expectations() {
    for change in ["original", "sidecar", "unpaired", "hardlink", "symlink"] {
        let (f, baseline) = setup();
        let (w, b, s) = (&f.workspace, &f.binding, &f.state);
        let req = request(&baseline);
        let pending = prepare_sidecar_append(w, b, s, &req).unwrap();
        let original = w.join(req.original);
        let sidecar = w.join(req.sidecar);
        match change {
            "original" => fs::write(original, "different").unwrap(),
            "sidecar" => fs::write(sidecar, "intervening edit").unwrap(),
            "unpaired" => fs::rename(original, w.join("other")).unwrap(),
            "hardlink" => fs::hard_link(original, w.join("other")).unwrap(),
            "symlink" => {
                fs::rename(&sidecar, w.join("other")).unwrap();
                symlink(w.join("other"), sidecar).unwrap();
            }
            _ => unreachable!(),
        }
        let before = f.snapshot();
        assert!(
            matches!(
                prepare_sidecar_append(w, b, s, &req),
                Err(IndexError::Source)
            ),
            "{change}"
        );
        assert_eq!(inspect_pending_append(w, b, s).unwrap(), Some(pending));
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn refuses_incorrect_expectations_and_unavailable_state_before_recording_anything() {
    let (f, baseline) = setup();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let before = f.snapshot();
    for req in [
        SidecarAppend {
            binding_sha256: "wrong",
            ..request(&baseline)
        },
        SidecarAppend {
            archive_root: "other",
            ..request(&baseline)
        },
        SidecarAppend {
            original: "../other",
            ..request(&baseline)
        },
        SidecarAppend {
            sidecar: "archive/missing.md",
            ..request(&baseline)
        },
        SidecarAppend {
            expected_sha256: &baseline.files[0].sha256,
            ..request(&baseline)
        },
    ] {
        assert!(matches!(
            prepare_sidecar_append(w, b, s, &req),
            Err(IndexError::Source)
        ));
        assert_eq!(f.snapshot(), before);
    }
    fs::rename(s, s.with_file_name("offline")).unwrap();
    let offline = f.snapshot();
    assert!(prepare_sidecar_append(w, b, s, &request(&baseline)).is_err());
    assert!(inspect_pending_append(w, b, s).is_err());
    assert_eq!(f.snapshot(), offline);
}

#[test]
fn only_bounded_literal_text_and_one_exact_request_are_accepted() {
    let (f, baseline) = setup();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let before = f.snapshot();
    for suffix in ["", "\0", &"é".repeat(2049)] {
        let bad = SidecarAppend {
            suffix,
            ..request(&baseline)
        };
        assert!(matches!(
            prepare_sidecar_append(w, b, s, &bad),
            Err(IndexError::InvalidAppend)
        ));
        assert_eq!(f.snapshot(), before);
    }
    let max = SidecarAppend {
        suffix: &"é".repeat(2048),
        ..request(&baseline)
    };
    prepare_sidecar_append(w, b, s, &max).unwrap();
    let pending = f.snapshot();
    assert!(matches!(
        prepare_sidecar_append(w, b, s, &request(&baseline)),
        Err(IndexError::AppendConflict)
    ));
    assert_eq!(f.snapshot(), pending);
}

#[test]
fn rejects_crossed_pair_even_with_both_revisions_correct() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    fs::write(w.join("archive/other.pdf"), b"other original").unwrap();
    fs::write(w.join("archive/other.pdf.md"), b"other notes").unwrap();
    f.init().unwrap();
    refresh_index(w, b, s).unwrap();
    let baseline = capture_baseline(w, b).unwrap();
    let other = baseline
        .files
        .iter()
        .find(|file| file.path == "archive/other.pdf.md")
        .unwrap();
    assert_eq!(other.original_path.as_deref(), Some("archive/other.pdf"));
    let crossed = SidecarAppend {
        sidecar: &other.path,
        expected_sha256: &other.sha256,
        ..request(&baseline)
    };
    let before = f.snapshot();
    let error = prepare_sidecar_append(w, b, s, &crossed).expect_err("accepted a crossed pair");
    assert!(matches!(error, IndexError::Source), "{error:?}");
    assert_eq!(inspect_pending_append(w, b, s).unwrap(), None);
    assert!(f.snapshot() == before, "crossed pair changed the fixture");

    let sources = snapshot(w);
    let valid = prepare_sidecar_append(w, b, s, &request(&baseline)).unwrap();
    assert_eq!(valid.original, "archive/nota.pdf");
    assert_eq!(valid.sidecar, "archive/nota.pdf.md");
    assert_eq!(inspect_pending_append(w, b, s).unwrap(), Some(valid));
    assert!(snapshot(w) == sources, "valid pair changed the workspace");
}

#[test]
fn accepts_exactly_one_mib_of_prior_plus_suffix_but_rejects_one_more_byte() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let prior = vec![b' '; 1_048_576 - 3];
    fs::write(w.join("archive/nota.pdf.md"), &prior).unwrap();
    f.init().unwrap();
    refresh_index(w, b, s).unwrap();
    let baseline = capture_baseline(w, b).unwrap();

    let over = SidecarAppend {
        suffix: "\né!",
        ..request(&baseline)
    };
    let before = f.snapshot();
    let error = prepare_sidecar_append(w, b, s, &over).expect_err("accepted an oversized append");
    assert!(matches!(error, IndexError::InvalidAppend), "{error:?}");
    assert_eq!(inspect_pending_append(w, b, s).unwrap(), None);
    assert!(f.snapshot() == before, "oversize changed the fixture");

    let sources = snapshot(w);
    let exact = SidecarAppend {
        suffix: "\né",
        ..request(&baseline)
    };
    let pending = prepare_sidecar_append(w, b, s, &exact).unwrap();
    assert_eq!(
        pending.proposed_sha256,
        "46591f21171c19840a2a9899e16f13b6a2cd96742cde9824e9e8707b43259ca1"
    );
    assert_eq!(inspect_pending_append(w, b, s).unwrap(), Some(pending));
    assert!(snapshot(w) == sources, "max append changed the workspace");
}

#[test]
fn only_refresh_adds_pending_storage_without_losing_generation_history() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    f.init().unwrap();
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    let view = inspect_index(w, b, s).unwrap();
    let doc = assert_document(
        w,
        b,
        s,
        &view.generation,
        &[vec![
            view.occurrences.into_iter().next().unwrap().occurrence_id,
        ]],
    )
    .unwrap();
    // Reproduce the exact previous store, including an assertion.
    rusqlite::Connection::open(s.join("index/store.sqlite3"))
        .unwrap()
        .execute_batch(
            "DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; DROP TABLE reply_sent; DROP TABLE reply_approvals; DROP TABLE reply_drafts; DROP TABLE work_evidence; DROP TABLE work_versions; DROP TABLE mail_imports; DROP TABLE filing_operations; DROP TABLE filing_approvals; DROP TABLE filing_plans; DROP TABLE extraction_terms; DROP TABLE extraction_attempts; DROP TABLE pending_append; PRAGMA user_version=3",
        )
        .unwrap();
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 3);
    let before = f.snapshot();
    assert!(matches!(
        inspect_extraction_attempts(w, b, s),
        Err(IndexError::NotRefreshed)
    ));
    let baseline = capture_baseline(w, b).unwrap();
    assert!(matches!(
        prepare_sidecar_append(w, b, s, &request(&baseline)),
        Err(IndexError::NotRefreshed)
    ));
    assert!(matches!(
        inspect_pending_append(w, b, s),
        Err(IndexError::NotRefreshed)
    ));
    assert_eq!(f.snapshot(), before);
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    assert_eq!(inspect_index(w, b, s).unwrap().assertions, [doc]);
    assert!(inspect_pending_append(w, b, s).unwrap().is_none());
}
