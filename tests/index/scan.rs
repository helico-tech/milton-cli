use super::{Fixture, fixture, snapshot};
use milton::capture_baseline;
use milton::{ExtractionRequest, ExtractionStatus, extract_scan, inspect_extraction_attempts};
use milton::{Generation, OccurrenceId, init_index, inspect_index, refresh_index, verify_scan};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::MetadataExt};
use std::{path::Path, process::Command};

const IMAGE: &[u8] = b"P5\n2 1\n255\n# ";

fn digest(f: &Fixture) -> String {
    capture_baseline(&f.workspace, &f.binding)
        .unwrap()
        .files
        .remove(0)
        .sha256
}

fn setup(bytes: &[u8]) -> (Fixture, Generation, OccurrenceId) {
    let f = fixture();
    fs::write(f.workspace.join("archive/nota.pdf"), bytes).unwrap();
    init_index(&f.workspace, &f.binding, &f.state).unwrap();
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    let mut view = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
    (f, view.generation, view.occurrences.remove(0).occurrence_id)
}

#[test]
fn extraction_cli_requires_build_trust_before_opening_state() {
    let (f, generation, id) = setup(IMAGE);
    let before = f.snapshot();
    let invoke = || {
        let mut cmd = f.cli_at("extract", &f.state.join("missing"));
        cmd.env("MILTON_OCR_DESCRIPTOR", "runtime-secret").args([
            "--generation",
            &generation.0,
            "--occurrence",
            &id.0,
            "--input-sha256",
            &digest(&f),
        ]);
        cmd
    };
    super::error(invoke().output().unwrap(), "extraction_unavailable");
    for arg in ["--engine", "--model", "--adapter", "--flags"] {
        let out = invoke().args([arg, "runtime-secret"]).output().unwrap();
        assert!(!String::from_utf8_lossy(&out.stderr).contains("runtime-secret"));
        super::error(out, "invalid_arguments");
    }
    assert_eq!(f.snapshot(), before);
}

#[test]
fn extraction_cli_uses_only_embedded_pins_and_requires_explicit_retry() {
    use serde_json::{Value, json};
    use std::os::unix::fs::DirBuilderExt;
    let (f, generation, id) = setup(IMAGE);
    let original = snapshot(&f.workspace);
    let root = f.binding.with_file_name("private installation");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    fs::create_dir(root.join("model")).unwrap();
    let exe = root.join("bin/tesseract");
    let model = root.join("model/eng.traineddata");
    let req = native_request(&generation, &id, &exe);
    let hex = |pin: [u8; 32]| pin.map(|byte| format!("{byte:02x}")).concat();
    let descriptor = json!({"root": root,
        "engine_sha256": hex(req.engine_sha256), "model_sha256": hex(req.model_sha256)});
    let target = tempfile::tempdir().unwrap();
    let build = |descriptor: Option<&Value>| {
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .args([
                "build",
                "--locked",
                "--offline",
                "--bin",
                "milton",
                "--target-dir",
            ])
            .arg(target.path())
            .env_remove("MILTON_OCR_DESCRIPTOR");
        if let Some(value) = descriptor {
            cargo.env("MILTON_OCR_DESCRIPTOR", value.to_string());
        }
        assert!(cargo.status().unwrap().success());
    };
    let invoke = |generation: &Generation, input: &str| {
        let mut cmd = Command::new(target.path().join("debug/milton"));
        cmd.env("MILTON_OCR_DESCRIPTOR", "ignored")
            .args(f.cli("extract").get_args())
            .args([
                "--generation",
                &generation.0,
                "--occurrence",
                &id.0,
                "--input-sha256",
                input,
            ]);
        cmd
    };
    let extract = || invoke(&generation, &digest(&f));
    let positional = json!([
        root,
        descriptor["engine_sha256"],
        descriptor["model_sha256"]
    ]);
    build(Some(&positional));
    super::error(extract().output().unwrap(), "extraction_unavailable");
    let invalid_input = || invoke(&generation, "invalid").output().unwrap();
    for key in ["engine_sha256", "model_sha256"] {
        let mut malformed = descriptor.clone();
        malformed[key] = json!("invalid");
        build(Some(&malformed));
        super::error(invalid_input(), "extraction_unavailable");
    }
    build(Some(&descriptor));
    super::error(invalid_input(), "invalid_index_source");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    super::error(extract().output().unwrap(), "extraction_unavailable");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(f.success("attempts", &[]), json!([]));
    let out = extract().output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let failed: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(failed["error"]["code"], "extraction_failed");
    let first = &failed["attempt"];
    assert_eq!(first["failure"], "unavailable");
    assert_eq!(first["expected_model"], descriptor["model_sha256"]);
    assert_eq!(first["observed_engine"], descriptor["engine_sha256"]);
    assert_eq!(first["observed_model"], Value::Null);
    assert_eq!(f.success("attempts", &[]), json!([first]));
    fs::write(&model, MODEL).unwrap();
    super::error(extract().output().unwrap(), "extraction_conflict");
    let retry = ["--prior-id", first["attempt_id"].as_str().unwrap()];
    let mut changed = descriptor.clone();
    changed["model_sha256"] = json!("0".repeat(64));
    build(Some(&changed));
    super::error(
        extract().args(retry).output().unwrap(),
        "extraction_conflict",
    );
    build(Some(&descriptor));
    let out = extract().args(retry).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let success: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(success["status"], "succeeded");
    assert_eq!(success["prior_id"], first["attempt_id"]);
    assert_eq!(success["expected_adapter"], hex(req.adapter_sha256));
    assert_eq!(success["delivered_sha256"], digest(&f));
    assert_eq!(
        f.hits(MODEL)[0]["extraction_match"]["attempt_id"],
        success["attempt_id"]
    );
    super::error(
        extract().args(retry).output().unwrap(),
        "extraction_conflict",
    );
    let history = f.success("attempts", &[]);
    assert_eq!(history, json!([first, success]));
    assert_eq!(
        history,
        json!(inspect_extraction_attempts(&f.workspace, &f.binding, &f.state).unwrap())
    );
    f.success("refresh", &[]);
    super::error(extract().output().unwrap(), "stale_generation");
    let current = inspect_index(&f.workspace, &f.binding, &f.state)
        .unwrap()
        .generation;
    super::error(
        super::closed_output::run(invoke(&current, &digest(&f)), false),
        "output_failed",
    );
    let recorded = f.success("attempts", &[]);
    assert_eq!(recorded.as_array().unwrap().len(), 3);
    assert_eq!(recorded[2]["status"], "succeeded");
    assert_eq!(snapshot(&f.workspace), original);
    f.write_journal(&[]);
    let before = f.snapshot();
    super::error(
        invoke(&current, &digest(&f)).output().unwrap(),
        "interrupted_commit",
    );
    assert_eq!(f.snapshot(), before);
    assert_eq!(
        f.success("recover", &[]),
        json!({"schema_version":14,"recovered":true})
    );
    build(None);
    super::error(
        invoke(&current, &digest(&f)).output().unwrap(),
        "extraction_unavailable",
    );
    assert_eq!(f.success("attempts", &[]), recorded);
}

pub(super) fn adapter(exe: &Path) -> [u8; 32] {
    compile(exe, "tests/fixtures/extract.rs")
}

fn compile(exe: &Path, source: &str) -> [u8; 32] {
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", source, "-o"])
            .arg(exe)
            .status()
            .unwrap()
            .success()
    );
    Sha256::digest(fs::read(exe).unwrap()).into()
}

const MODEL: &str = "privatetoken";

fn request<'a>(
    generation: &'a Generation,
    id: &'a OccurrenceId,
    exe: &'a Path,
    pin: [u8; 32],
) -> ExtractionRequest<'a> {
    ExtractionRequest {
        generation,
        occurrence_id: id,
        input_sha256: Sha256::digest(IMAGE).into(),
        executable: exe,
        adapter_sha256: pin,
        engine_sha256: pin,
        model_sha256: Sha256::digest(MODEL).into(),
        prior_id: None,
    }
}

fn native_request<'a>(
    generation: &'a Generation,
    id: &'a OccurrenceId,
    exe: &'a Path,
) -> ExtractionRequest<'a> {
    let mut req = request(
        generation,
        id,
        exe,
        compile(exe, "tests/fixtures/native.rs"),
    );
    req.adapter_sha256 = [
        0xed, 0xeb, 0xcd, 0x09, 0x1c, 0x3a, 0xce, 0x3a, 0x40, 0x2e, 0xea, 0x5a, 0xa6, 0xa6, 0xc8,
        0x0c, 0xc6, 0xb6, 0xdd, 0x80, 0xbc, 0x3d, 0x3f, 0x9e, 0xa4, 0x78, 0x53, 0x46, 0xf3, 0x43,
        0xb7, 0xc5,
    ];
    req
}

// Native fixture tokens occur only in extracted text. The CLI opts into the
// enriched API; the original path/sidecar API must never return these hits.
fn native_hits(f: &Fixture, query: &str) -> Vec<milton::EnrichedSearchHit> {
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    assert!(milton::search_index(w, b, s, query).unwrap().is_empty());
    let hits = milton::search_index_with_extractions(w, b, s, query).unwrap();
    assert_eq!(
        f.success("search", &[query]),
        serde_json::json!({"hits": hits, "without_current_text": 1})
    );
    hits
}

#[test]
fn extraction_native_requires_the_approved_model_and_explicit_retry() {
    let (f, generation, id) = setup(IMAGE);
    let exe = f.binding.with_file_name("native double");
    let models = exe.with_file_name("english model");
    fs::create_dir(&models).unwrap();
    let mut req = native_request(&generation, &id, &exe);
    let run = |r: &ExtractionRequest| {
        milton::extract_scan_tesseract(&f.workspace, &f.binding, &f.state, r, &models).unwrap()
    };
    let first = run(&req);
    assert_eq!(
        first.status,
        ExtractionStatus::Failed {
            failure: "unavailable".into()
        }
    );
    assert_eq!(
        first.observed_adapter.as_ref(),
        Some(&first.expected_adapter)
    );
    assert_eq!(first.observed_engine.as_ref(), Some(&first.expected_engine));
    assert_eq!(first.observed_model, None);
    assert_eq!(first.delivered_sha256, None);
    assert!(native_hits(&f, MODEL).is_empty());
    fs::write(models.join("eng.traineddata"), MODEL).unwrap();
    req.prior_id = Some(&first.attempt_id);
    let second = run(&req);
    assert_eq!(second.status, ExtractionStatus::Succeeded);
    assert_eq!(second.prior_id.as_ref(), req.prior_id);
    assert_eq!(second.observed_model.as_ref(), Some(&second.expected_model));
    assert_eq!(second.delivered_sha256, Some(digest(&f)));
    assert!(!serde_json::to_string(&second).unwrap().contains(MODEL));
    assert_eq!(
        serde_json::to_value(native_hits(&f, MODEL)).unwrap(),
        serde_json::json!([{
            "occurrence_id":id,"path":"archive/nota.pdf","sidecar":"archive/nota.pdf.md",
            "path_match":false,"sidecar_match":false,
            "extraction_match":{"attempt_id":second.attempt_id,"generation":generation,
                "profile":"p5-stdin-utf8-v1",
                "adapter_sha256":"edebcd091c3ace3a402eea5aa6a6c80cc6b6dd80bc3d3f9ea4785346f343b7c5",
                "engine_sha256":first.observed_engine,"model_sha256":second.observed_model}
        }])
    );
    assert_eq!(
        inspect_extraction_attempts(&f.workspace, &f.binding, &f.state).unwrap(),
        [first, second]
    );
}

#[test]
fn extraction_native_rechecks_each_revision_without_inventing_observations() {
    let (f, generation, id) = setup(IMAGE);
    let exe = f.binding.with_file_name("native double");
    let models = exe.with_file_name("english model");
    fs::create_dir(&models).unwrap();
    let model = models.join("eng.traineddata");
    let req = native_request(&generation, &id, &exe);
    let original = exe.with_extension("saved");
    for change in [
        "profile",
        "engine",
        "model",
        "during model",
        "during engine",
    ] {
        let current = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
        let mut r = ExtractionRequest {
            generation: &current.generation,
            ..req
        };
        fs::write(&model, MODEL).unwrap();
        match change {
            "profile" => r.adapter_sha256 = [0; 32],
            "engine" => {
                fs::rename(&exe, &original).unwrap();
                fs::write(&exe, "other").unwrap();
            }
            "model" => fs::write(&model, "other").unwrap(),
            _ => {
                fs::write(&model, change).unwrap();
                r.model_sha256 = Sha256::digest(change).into();
            }
        }
        let attempt =
            milton::extract_scan_tesseract(&f.workspace, &f.binding, &f.state, &r, &models)
                .unwrap();
        let during = change.starts_with("during");
        assert_eq!(
            attempt.status,
            ExtractionStatus::Failed {
                failure: if during {
                    "adapter_failed"
                } else {
                    "revision_mismatch"
                }
                .into()
            },
            "{change}"
        );
        assert_eq!(attempt.delivered_sha256, during.then(|| digest(&f)));
        assert!(native_hits(&f, if during { "during" } else { MODEL }).is_empty());
        assert_eq!(
            attempt.observed_adapter.as_ref() != Some(&attempt.expected_adapter),
            change == "profile"
        );
        let other = "d9298a10d1b0735837dc4bd85dac641b0f3cef27a47e5d53a54f2f3f5b2fcffa".to_owned();
        assert_eq!(
            attempt.observed_engine,
            Some(if change == "engine" {
                other.clone()
            } else {
                attempt.expected_engine
            })
        );
        assert_eq!(
            attempt.observed_model,
            Some(if change == "model" {
                other
            } else {
                attempt.expected_model
            })
        );
        if change == "engine" {
            fs::rename(&original, &exe).unwrap();
        }
        refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    }
}

#[test]
fn extraction_native_never_records_partial_delivery() {
    const CHILD: &str = "MILTON_NATIVE_DELIVERY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "scan::extraction_native_never_records_partial_delivery",
        ])
        .env(CHILD, "1")
        .stdout(std::process::Stdio::piped());
        // Several 4 MiB deliveries can exceed the shared guard on a busy machine.
        let output = super::watched_for(std::time::Duration::from_secs(20), &mut cmd, |_| {});
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    }
    let mut image = b"P5\n4096 1024\n255\n".to_vec();
    image.resize(image.len() + 4096 * 1024, 0);
    let (f, generation, id) = setup(&image);
    let exe = f.binding.with_file_name("native double");
    let models = exe.with_file_name("english model");
    fs::create_dir(&models).unwrap();
    fs::write(models.join("eng.traineddata"), MODEL).unwrap();
    let mut req = native_request(&generation, &id, &exe);
    req.input_sha256 = Sha256::digest(&image).into();
    let run = |r: &ExtractionRequest| {
        milton::extract_scan_tesseract(&f.workspace, &f.binding, &f.state, r, &models).unwrap()
    };
    let full = run(&req);
    assert_eq!(full.status, ExtractionStatus::Succeeded);
    assert_eq!(full.delivered_sha256, Some(digest(&f)));
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    let current = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
    req.generation = &current.generation;
    fs::write(models.join("eng.traineddata"), "partial").unwrap();
    req.model_sha256 = Sha256::digest("partial").into();
    let attempt = run(&req);
    assert!(!serde_json::to_string(&attempt).unwrap().contains("partial"));
    assert!(native_hits(&f, "partial").is_empty());
    assert!(native_hits(&f, MODEL).is_empty());
    assert_eq!(
        attempt.status,
        ExtractionStatus::Failed {
            failure: "adapter_failed".into()
        }
    );
    assert_eq!(attempt.delivered_sha256, None);
}

#[test]
fn extraction_records_verified_delivery_without_exporting_text() {
    let (f, generation, id) = setup(IMAGE);
    let exe = f.binding.with_file_name("adapter");
    let req = request(&generation, &id, &exe, adapter(&exe));
    fs::write(exe.with_extension("model"), MODEL).unwrap();
    let before = snapshot(&f.workspace);
    let result = extract_scan(&f.workspace, &f.binding, &f.state, &req).unwrap();
    assert_eq!(result.status, ExtractionStatus::Succeeded);
    assert_eq!(result.delivered_sha256, Some(digest(&f)));
    assert_eq!(
        result.observed_adapter,
        Some(result.expected_adapter.clone())
    );
    assert_eq!(result.observed_engine, result.observed_adapter);
    assert_eq!(result.observed_model, Some(result.expected_model.clone()));
    assert!(!serde_json::to_string(&result).unwrap().contains("private"));
    assert_eq!(
        inspect_extraction_attempts(&f.workspace, &f.binding, &f.state).unwrap(),
        std::slice::from_ref(&result)
    );
    assert_eq!(
        f.success("search", &[MODEL]),
        serde_json::json!({"hits":[{
            "occurrence_id":id,"path":"archive/nota.pdf","sidecar":"archive/nota.pdf.md",
            "path_match":false,"sidecar_match":false,
            "extraction_match":{"attempt_id":result.attempt_id,"generation":generation,
                "profile":result.profile,"adapter_sha256":result.expected_adapter,
                "engine_sha256":result.expected_engine,"model_sha256":result.expected_model}
        }], "without_current_text": 1})
    );
    assert!(
        milton::search_index(&f.workspace, &f.binding, &f.state, MODEL)
            .unwrap()
            .is_empty()
    );
    let enriched =
        milton::search_index_with_extractions(&f.workspace, &f.binding, &f.state, MODEL).unwrap();
    assert_eq!(enriched.len(), 1);
    assert_eq!(enriched[0].hit.occurrence_id, id.0);
    assert_eq!(
        enriched[0].extraction_match.as_ref().unwrap().attempt_id,
        result.attempt_id
    );
    assert_eq!(before, snapshot(&f.workspace));
}

#[test]
fn extraction_merges_sources_by_occurrence_in_path_order_not_extraction_order() {
    let (f, _, _) = setup(IMAGE);
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    fs::write(w.join("archive/nota.pdf.md"), "nota notes").unwrap();
    for name in ["a.pgm", "z.pgm"] {
        fs::write(w.join("archive").join(name), IMAGE).unwrap();
    }
    refresh_index(w, b, s).unwrap();
    let view = inspect_index(w, b, s).unwrap();
    let exe = f.binding.with_file_name("adapter");
    let pin = adapter(&exe);
    let model = "nota privatepixels";
    fs::write(exe.with_extension("model"), model).unwrap();
    let extract = |i: usize| {
        let mut req = request(
            &view.generation,
            &view.occurrences[i].occurrence_id,
            &exe,
            pin,
        );
        req.model_sha256 = Sha256::digest(model).into();
        extract_scan(w, b, s, &req).unwrap().attempt_id.0
    };
    let second = extract(1);
    let first = extract(0);
    // Downstream users can still construct and exhaustively match the original type.
    let mut legacy: Vec<milton::SearchHit> = milton::search_index(w, b, s, "nota").unwrap();
    assert_eq!(legacy.len(), 1);
    let milton::SearchHit {
        occurrence_id,
        path,
        sidecar,
        path_match,
        sidecar_match,
    } = legacy.pop().unwrap();
    let mixed = milton::SearchHit {
        occurrence_id,
        path,
        sidecar,
        path_match,
        sidecar_match,
    };
    let occurrence_id = &view.occurrences[1].occurrence_id.0;
    assert_eq!(
        serde_json::json!(mixed),
        serde_json::json!({
            "occurrence_id":occurrence_id, "path":"archive/nota.pdf", "sidecar":"archive/nota.pdf.md",
            "path_match":true,"sidecar_match":true
        })
    );
    assert!(
        milton::search_index(w, b, s, "privatepixels")
            .unwrap()
            .is_empty()
    );

    let hits = f.hits("nota");
    let enriched: Vec<milton::EnrichedSearchHit> =
        milton::search_index_with_extractions(w, b, s, "nota").unwrap();
    assert_eq!(serde_json::json!(enriched), serde_json::json!(hits));
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["path"], "archive/a.pgm");
    assert_eq!(hits[0]["extraction_match"]["attempt_id"], first);
    assert_eq!(hits[1]["path"], "archive/nota.pdf");
    assert_eq!(hits[1]["extraction_match"]["attempt_id"], second);
    assert_eq!(hits[1]["path_match"], true);
    assert_eq!(hits[1]["sidecar_match"], true);
    assert!(f.hits("notes")[0].get("extraction_match").is_none());
    assert!(f.hits("nota OR privatepixels").is_empty());
    assert_eq!(f.hits("nota privatepixels").len(), 2);
    let human = Command::new(env!("CARGO_BIN_EXE_milton"))
        .args(["index", "search"])
        .arg(w)
        .arg("nota")
        .arg("--binding")
        .arg(b)
        .arg("--state")
        .arg(s)
        .output()
        .unwrap();
    assert!(human.status.success() && human.stderr.is_empty());
    assert_eq!(
        String::from_utf8(human.stdout).unwrap(),
        format!(
            "Hits: 2\n  {} archive/a.pgm [extraction: {first}]\n  {occurrence_id} archive/nota.pdf [path] [sidecar: archive/nota.pdf.md] [extraction: {second}]\nDocuments without current text: 1. Run `milton index read`.\n",
            view.occurrences[0].occurrence_id.0
        )
    );
    f.success("rebuild", &[]);
    assert_eq!(f.hits("nota"), hits);
}

#[test]
fn extraction_rebuild_restores_only_current_successes_without_inputs() {
    let (f, generation, id) = setup(IMAGE);
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let exe = f.binding.with_file_name("adapter");
    let req = request(&generation, &id, &exe, adapter(&exe));
    fs::write(exe.with_extension("model"), MODEL).unwrap();
    let result = extract_scan(w, b, s, &req).unwrap();
    let hits = f.hits(MODEL);
    assert_eq!(hits.len(), 1);
    let original = w.join("archive/nota.pdf");
    let sidecar = original.with_extension("pdf.md");
    fs::write(&sidecar, [0xff]).unwrap();
    super::error(f.cli("refresh").output().unwrap(), "invalid_index_source");
    assert_eq!(f.hits(MODEL), hits);
    fs::remove_file(exe).unwrap();
    fs::remove_file(&original).unwrap();
    let inject = || {
        rusqlite::Connection::open(f.db())
            .unwrap()
            .execute_batch(
                "DELETE FROM extraction_terms;
                 INSERT INTO extraction_terms(rowid,body)
                 SELECT sequence,'staletoken' FROM extraction_attempts;",
            )
            .unwrap()
    };
    inject();
    assert!(f.hits(MODEL).is_empty());
    assert_eq!(f.hits("staletoken"), hits);
    f.success("rebuild", &[]);
    assert_eq!(f.hits(MODEL), hits);
    assert!(f.hits("staletoken").is_empty());
    fs::write(&sidecar, "notes").unwrap();
    fs::write(&original, IMAGE).unwrap();
    f.success("refresh", &[]);
    assert!(f.hits(MODEL).is_empty());
    inject();
    assert!(f.hits("staletoken").is_empty());
    fs::remove_file(&original).unwrap();
    f.success("refresh", &[]);
    assert!(f.hits(MODEL).is_empty());
    fs::write(&original, IMAGE).unwrap();
    f.success("refresh", &[]);
    f.success("rebuild", &[]);
    assert_eq!(f.hits("nota")[0]["occurrence_id"], id.0);
    assert!(f.hits(MODEL).is_empty());
    assert_eq!(inspect_extraction_attempts(w, b, s).unwrap(), [result]);
}

#[test]
fn extraction_cannot_start_without_schema_seven() {
    let (f, generation, id) = setup(IMAGE);
    rusqlite::Connection::open(f.db())
        .unwrap()
        .execute_batch("DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; DROP TABLE reply_sent; DROP TABLE reply_approvals; DROP TABLE reply_drafts; DROP TABLE work_evidence; DROP TABLE work_versions; DROP TABLE mail_imports; DROP TABLE filing_operations; DROP TABLE filing_approvals; DROP TABLE filing_plans; DROP TABLE extraction_terms; PRAGMA user_version=6")
        .unwrap();
    let req = request(&generation, &id, &f.binding, [0; 32]);
    let before = f.snapshot();
    assert_eq!(
        extract_scan(&f.workspace, &f.binding, &f.state, &req)
            .unwrap_err()
            .code(),
        "index_not_refreshed"
    );
    assert_eq!(f.snapshot(), before);
}

#[test]
fn extraction_term_write_error_rolls_back_success() {
    let (f, generation, id) = setup(IMAGE);
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let exe = f.binding.with_file_name("adapter");
    let req = request(&generation, &id, &exe, adapter(&exe));
    fs::write(exe.with_extension("model"), MODEL).unwrap();
    // A stale row collides with the next attempt's sequence only at publication.
    let db = rusqlite::Connection::open(f.db()).unwrap();
    db.execute(
        "INSERT INTO extraction_terms(rowid,body) VALUES(1,'staletoken')",
        [],
    )
    .unwrap();
    assert_eq!(
        extract_scan(w, b, s, &req).unwrap_err().code(),
        "invalid_index_database"
    );
    assert!(exe.with_extension("ran").exists());
    assert!(f.hits("staletoken").is_empty());
    let history = inspect_extraction_attempts(w, b, s).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].status, ExtractionStatus::Started);
    f.success("rebuild", &[]);
    assert!(f.hits(MODEL).is_empty());
}

#[test]
fn extraction_requires_matching_pins_and_explicit_leaf_retry() {
    let (f, generation, id) = setup(IMAGE);
    let exe = f.binding.with_file_name("adapter");
    let saved = exe.with_extension("saved");
    let mut req = request(&generation, &id, &exe, adapter(&saved));
    let run = |r: &ExtractionRequest| extract_scan(&f.workspace, &f.binding, &f.state, r);
    let first = run(&req).unwrap();
    assert_eq!(
        first.status,
        ExtractionStatus::Failed {
            failure: "unavailable".into()
        }
    );
    assert_eq!(first.observed_adapter, None);
    assert_eq!(first.delivered_sha256, None);
    assert_eq!(run(&req).unwrap_err().code(), "extraction_conflict");
    req.prior_id = Some(&first.attempt_id);
    fs::rename(saved, &exe).unwrap();
    let model = exe.with_extension("model");
    fs::write(&model, "wrong").unwrap();
    req.engine_sha256 = [7; 32];
    assert_eq!(run(&req).unwrap_err().code(), "extraction_conflict");
    req.engine_sha256 = req.adapter_sha256;
    let second = run(&req).unwrap();
    assert_eq!(second.prior_id.as_ref(), req.prior_id);
    assert_eq!(
        second.status,
        ExtractionStatus::Failed {
            failure: "revision_mismatch".into()
        }
    );
    assert_eq!(
        second.observed_model,
        Some("8810ad581e59f2bc3928b261707a71308f7e139eb04820366dc4d5c18d980225".into())
    );
    assert_eq!(second.delivered_sha256, None);
    assert!(!exe.with_extension("ran").exists());
    fs::write(&model, MODEL).unwrap();
    assert_eq!(run(&req).unwrap_err().code(), "extraction_conflict");
    req.prior_id = Some(&second.attempt_id);
    let third = run(&req).unwrap();
    assert_eq!(third.status, ExtractionStatus::Succeeded);
    assert_eq!(
        f.hits(MODEL)[0]["extraction_match"]["attempt_id"],
        third.attempt_id.0
    );
    assert_eq!(third.prior_id.as_ref(), req.prior_id);
    req.prior_id = Some(&third.attempt_id);
    assert_eq!(run(&req).unwrap_err().code(), "extraction_conflict");
    assert_eq!(
        inspect_extraction_attempts(&f.workspace, &f.binding, &f.state).unwrap(),
        [first, second, third]
    );
}

#[test]
fn extraction_preserves_delivery_on_rejected_child_output() {
    let (f, generation, id) = setup(IMAGE);
    let exe = f.binding.with_file_name("adapter");
    let mut req = request(&generation, &id, &exe, adapter(&exe));
    for (model, reason) in [
        ("private partial", "adapter_failed"),
        ("private\0token", "invalid_output"),
        ("", "invalid_output"),
    ] {
        fs::write(exe.with_extension("model"), model).unwrap();
        req.model_sha256 = Sha256::digest(model).into();
        let current = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
        let result = extract_scan(
            &f.workspace,
            &f.binding,
            &f.state,
            &ExtractionRequest {
                generation: &current.generation,
                ..req
            },
        )
        .unwrap();
        assert_eq!(
            result.status,
            ExtractionStatus::Failed {
                failure: reason.into()
            }
        );
        assert_eq!(result.delivered_sha256, Some(digest(&f)));
        assert!(!serde_json::to_string(&result).unwrap().contains("private"));
        assert!(f.hits("private").is_empty());
        refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    }
}

fn wait_for(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "missing fixture receipt"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn extraction_rechecks_before_publication() {
    let (f, generation, id) = setup(IMAGE);
    let exe = f.binding.with_file_name("adapter");
    let req = request(&generation, &id, &exe, adapter(&exe));
    let original = f.workspace.join("archive/nota.pdf");
    let model = exe.with_extension("model");
    let pause = exe.with_extension("pause");
    let ran = exe.with_extension("ran");
    for change in [
        "substitute",
        "edit",
        "model",
        "state",
        "binding",
        "extra",
        "evidence",
    ] {
        fs::write(&model, MODEL).unwrap();
        fs::write(&pause, []).unwrap();
        let current = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
        let saved = exe.with_extension(change);
        let result = std::thread::scope(|s| {
            let worker = s.spawn(|| {
                extract_scan(
                    &f.workspace,
                    &f.binding,
                    &f.state,
                    &ExtractionRequest {
                        generation: &current.generation,
                        ..req
                    },
                )
            });
            wait_for(&ran);
            assert_eq!(f.status().unwrap_err().code(), "index_busy");
            match change {
                "substitute" => {
                    fs::rename(&original, &saved).unwrap();
                    fs::write(&original, IMAGE).unwrap();
                }
                "edit" => fs::write(&original, b"P5\n2 1\n255\nxx").unwrap(),
                "model" => fs::write(&model, "other").unwrap(),
                "state" => fs::rename(&f.state, &saved).unwrap(),
                "binding" => fs::rename(&f.binding, &saved).unwrap(),
                "extra" => fs::write(f.state.join("unexpected"), []).unwrap(),
                // A non-cooperating commit also proves the child runs outside SQL.
                "evidence" => {
                    rusqlite::Connection::open(f.db()).unwrap().execute("UPDATE extraction_attempts SET expected_model=zeroblob(32) WHERE status='started'",[]).unwrap();
                }
                _ => unreachable!(),
            }
            fs::remove_file(&pause).unwrap();
            worker.join().unwrap()
        });
        if matches!(change, "state" | "binding" | "extra" | "evidence") {
            assert!(result.is_err(), "{change}");
            match change {
                "state" => fs::rename(&saved, &f.state).unwrap(),
                "binding" => fs::rename(&saved, &f.binding).unwrap(),
                "extra" => fs::remove_file(f.state.join("unexpected")).unwrap(),
                _ => (),
            }
            assert_eq!(
                inspect_extraction_attempts(&f.workspace, &f.binding, &f.state)
                    .unwrap()
                    .last()
                    .unwrap()
                    .status,
                ExtractionStatus::Started
            );
        } else {
            let failed = result.unwrap();
            assert_eq!(
                failed.status,
                ExtractionStatus::Failed {
                    failure: if change == "model" {
                        "adapter_failed"
                    } else {
                        "source_changed"
                    }
                    .into()
                }
            );
            assert_eq!(failed.delivered_sha256, Some(failed.input_sha256));
        }
        fs::remove_file(&ran).unwrap();
        fs::write(&original, IMAGE).unwrap();
        refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    }
}

#[test]
fn extraction_death_leaves_only_an_explicitly_retryable_start() {
    const CHILD: &str = "MILTON_SYNTHETIC_EXTRACTION_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // Never accept paths or executable pins from the environment.
        let (f, generation, id) = setup(IMAGE);
        let exe = f.binding.with_file_name("adapter");
        let req = request(&generation, &id, &exe, adapter(&exe));
        fs::write(exe.with_extension("model"), MODEL).unwrap();
        fs::write(exe.with_extension("pause"), []).unwrap();
        extract_scan(&f.workspace, &f.binding, &f.state, &req).unwrap();
        panic!("expected termination");
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "scan::extraction_death_leaves_only_an_explicitly_retryable_start",
        ])
        .env(CHILD, "1")
        .env("TMPDIR", &root);
    let output = super::watched(&mut command, |child| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !fs::read_dir(&root)
            .unwrap()
            .any(|e| e.unwrap().path().join("adapter.ran").exists())
        {
            assert!(std::time::Instant::now() < deadline && child.try_wait().unwrap().is_none());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        child.kill().unwrap();
    });
    assert!(!output.status.success());
    let dir = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join("adapter.ran").exists())
        .unwrap();
    fs::remove_file(dir.join("adapter.pause")).unwrap();
    let (w, b, s) = (dir.join("work"), dir.join("binding"), dir.join("private"));
    let inspect = || inspect_extraction_attempts(&w, &b, &s).unwrap();
    let before = snapshot(&s);
    let history = inspect();
    assert_eq!(history, inspect());
    assert_eq!(before, snapshot(&s));
    assert_eq!(history.len(), 1);
    let start = &history[0];
    assert_eq!(start.status, ExtractionStatus::Started);
    assert_eq!(start.delivered_sha256, None);
    let exe = dir.join("adapter");
    let mut req = request(
        &start.generation,
        &start.occurrence_id,
        &exe,
        Sha256::digest(fs::read(&exe).unwrap()).into(),
    );
    req.prior_id = Some(&start.attempt_id);
    let success = extract_scan(&w, &b, &s, &req).unwrap();
    assert_eq!(success.status, ExtractionStatus::Succeeded);
    assert_eq!(success.prior_id.as_ref(), req.prior_id);
    refresh_index(&w, &b, &s).unwrap();
    assert_eq!(
        extract_scan(&w, &b, &s, &req).unwrap_err().code(),
        "stale_generation"
    );
    assert_eq!(inspect(), [history.into_iter().next().unwrap(), success]);
}

fn rejected(f: &Fixture, generation: &Generation, id: &OccurrenceId, sha: &str, code: &str) {
    let before = f.snapshot();
    let error = verify_scan(&f.workspace, &f.binding, &f.state, generation, id, sha)
        .err()
        .unwrap();
    assert_eq!(error.code(), code);
    assert_eq!(error.to_string(), format!("index operation failed: {code}"));
    assert_eq!(before, f.snapshot());
}

#[test]
fn rejects_crossed_evidence_stale_generation_and_absence() {
    let (f, old, id) = setup(IMAGE);
    let sha = digest(&f);
    let archive = f.workspace.join("archive");
    let path = archive.join("nota.pdf");
    let other = b"P5\n2 1\n255\n x";
    fs::write(archive.join("other"), other).unwrap();
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    let view = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
    let current = &view.generation;
    rejected(&f, &old, &id, &sha, "stale_generation");
    rejected(
        &f,
        current,
        &view.occurrences[1].occurrence_id,
        &sha,
        "invalid_index_source",
    );
    rejected(&f, current, &id, &"0".repeat(64), "invalid_index_source");
    fs::write(&path, other).unwrap();
    rejected(&f, current, &id, &sha, "invalid_index_source");
    fs::remove_file(&path).unwrap();
    rejected(&f, current, &id, &sha, "invalid_index_source");
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    fs::write(&path, IMAGE).unwrap();
    let view = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
    rejected(&f, &view.generation, &id, &sha, "occurrence_not_present");
}

#[test]
fn refuses_unsafe_entries_even_when_the_bytes_match() {
    let (f, generation, id) = setup(IMAGE);
    let sha = digest(&f);
    let path = f.workspace.join("archive/nota.pdf");
    let outside = f.workspace.join("outside");
    fs::hard_link(&path, &outside).unwrap();
    rejected(&f, &generation, &id, &sha, "invalid_index_source");
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    rejected(&f, &generation, &id, &sha, "invalid_index_source");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    rejected(&f, &generation, &id, &sha, "invalid_index_source");
}

#[test]
fn requires_both_shared_guards_and_verified_storage() {
    let (f, generation, id) = setup(IMAGE);
    let sha = digest(&f);
    for dir in [&f.workspace, &f.state] {
        let lock = fs::File::open(dir).unwrap();
        lock.try_lock().unwrap();
        rejected(&f, &generation, &id, &sha, "index_busy");
    }
    fs::write(f.workspace.join("archive/.milton-id"), b"wrong").unwrap();
    rejected(&f, &generation, &id, &sha, "unverified_archive");
}

#[test]
fn bounds_each_dimension_and_the_whole_file_including_the_header() {
    let (f, generation, id) = setup(IMAGE);
    for (width, height, error) in [
        (8192, 1, None),
        (1, 8192, None),
        (8193, 1, Some("invalid_index_source")),
        (1, 8193, Some("invalid_index_source")),
        (1465, 5726, None),                   // 8 MiB minus one byte
        (8192, 1024, Some("scan_too_large")), // raster alone is 8 MiB
    ] {
        let mut bytes = format!("P5\n{width} {height}\n255\n").into_bytes();
        bytes.resize(bytes.len() + width * height, b'\n');
        fs::write(f.workspace.join("archive/nota.pdf"), &bytes).unwrap();
        let sha = digest(&f);
        if let Some(code) = error {
            rejected(&f, &generation, &id, &sha, code);
        } else {
            let scan =
                verify_scan(&f.workspace, &f.binding, &f.state, &generation, &id, &sha).unwrap();
            assert_eq!(scan.bytes(), bytes);
        }
    }
}

#[test]
fn only_one_canonical_p5_raster_is_accepted_even_with_a_matching_digest() {
    let (f, generation, id) = setup(IMAGE);
    let path = f.workspace.join("archive/nota.pdf");
    for input in [
        b"filename.pgm\n".as_slice(),
        b"%PDF-1.7",
        b"P2\n1 1\n255\n0",
        b"P5\r\n1 1\n255\nx",
        b"P5\n#comment\n1 1\n255\nx",
        b"P5\n1  1\n255\nx",
        b"P5\n1\t1\n255\nx",
        b"P5\n01 1\n255\nx",
        b"P5\n1 +1\n255\nx",
        b"P5\n0 1\n255\n",
        b"P5\n9999999999999999999999 1\n255\nx",
        b"P5\n1 1\n256\nx",
        b"P5\n1 1\n255\n",
        b"P5\n1 1\n255\nxx",
        b"P5\n1 1\n255\nxP5\n1 1\n255\ny",
    ] {
        fs::write(&path, input).unwrap();
        rejected(&f, &generation, &id, &digest(&f), "invalid_index_source");
    }
}

#[test]
fn a_snapshot_original_that_became_a_sidecar_is_not_a_scan() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    fs::write(archive.join("a.md"), IMAGE).unwrap();
    f.init().unwrap();
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    let view = inspect_index(&f.workspace, &f.binding, &f.state).unwrap();
    let sha = digest(&f);
    fs::write(archive.join("a"), b"new original").unwrap();
    rejected(
        &f,
        &view.generation,
        &view.occurrences[0].occurrence_id,
        &sha,
        "invalid_index_source",
    );
}

#[test]
fn returns_exact_bytes_and_evidence_without_replacing_or_persisting_the_scan() {
    let (f, generation, id) = setup(IMAGE);
    let path = f.workspace.join("archive/nota.pdf");
    let held = fs::File::open(&path).unwrap();
    let before = f.snapshot();
    let sha = digest(&f);
    let scan = verify_scan(&f.workspace, &f.binding, &f.state, &generation, &id, &sha).unwrap();
    assert_eq!(scan.bytes(), IMAGE);
    assert_eq!(scan.generation(), &generation);
    assert_eq!(scan.occurrence_id(), &id);
    assert_eq!(scan.sha256(), sha);
    assert_eq!(before, f.snapshot());
    let old = held.metadata().unwrap();
    let now = path.metadata().unwrap();
    assert_eq!((old.dev(), old.ino()), (now.dev(), now.ino()));
}
