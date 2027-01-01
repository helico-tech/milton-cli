use super::*;
use crate::{FilingPlan, FilingRequest, FilingState, approve_filing, list_filing, plan_filing};
use std::os::unix::fs::PermissionsExt;

pub(super) fn plan(w: &Path, b: &Path, s: &Path) -> Result<FilingPlan> {
    let view = crate::inspect_index(w, b, s)?;
    let binding = std::path::absolute(b).unwrap();
    let dir = binding.parent().unwrap();
    Ok(plan_filing(
        w,
        b,
        s,
        &FilingRequest {
            generation: &view.generation,
            occurrence_id: &view.occurrences[0].occurrence_id,
            rule: &dir.join("rule.lua"),
            categories: &["invoice".into()],
            executable: &dir.join("rule-child"),
        },
    )?
    .unwrap())
}

#[test]
fn killed_plan_and_approval_commits_roll_back_separately() {
    killed_commits(|w, b, s| assert!(recover_index(w, b, s).unwrap().recovered));
}

#[test]
#[ignore = "requires the separately built ordinary milton executable"]
fn compiled_cli_recovers_killed_filing_commits() {
    let exe = std::path::PathBuf::from(std::env::var_os("MILTON_RECOVERY_CLI").unwrap());
    assert!(exe.is_absolute());
    killed_commits(|w, b, s| {
        let output = watched(
            Command::new(&exe)
                .args(["index", "recover", "--json"])
                .arg(w)
                .arg("--binding")
                .arg(b)
                .arg("--state")
                .arg(s)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            |_| {},
        );
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        assert_eq!(
            output.stdout,
            b"{\"schema_version\":8,\"recovered\":true}\n"
        );
    });
}

fn killed_commits(recover: impl Fn(&Path, &Path, &Path)) {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let sources = fixture::snapshot(w);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    let view = crate::inspect_index(w, b, s).unwrap();
    let exe = b.with_file_name("rule-child");
    fs::write(b.with_file_name("rule.lua"), "return 'invoice'").unwrap();
    // Synthetic transport fixture for the commit-only test. CLI tests run actual Lua.
    let candidate = serde_json::json!({"version":2,"category":"invoice","generation":view.generation,
        "occurrence_id":view.occurrences[0].occurrence_id,
        "sha256":crate::baseline::hex(&Sha256::digest(b"original"))});
    fs::write(
        &exe,
        format!("#!/bin/sh\nset -e\n/bin/cat >/dev/null\nprintf '%s' '{candidate}'\n"),
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let before = f.snapshot();
    kill_at_journal(&f, "filing_plan");
    assert!(matches!(
        list_filing(w, b, s),
        Err(IndexError::InterruptedCommit)
    ));
    recover(w, b, s);
    assert_eq!(f.snapshot(), before);
    assert!(list_filing(w, b, s).unwrap().is_empty());
    let saved = plan(w, b, s).unwrap();
    let proposed = f.snapshot();
    kill_at_journal(&f, "filing_approval");
    assert!(matches!(
        approve_filing(w, b, s, &saved.plan_id),
        Err(IndexError::InterruptedCommit)
    ));
    recover(w, b, s);
    assert_eq!(f.snapshot(), proposed);
    assert_eq!(
        list_filing(w, b, s).unwrap()[0].state,
        FilingState::Proposed
    );
    assert_eq!(
        approve_filing(w, b, s, &saved.plan_id).unwrap().plan_id,
        saved.plan_id
    );
    assert_eq!(
        list_filing(w, b, s).unwrap()[0].state,
        FilingState::Approved
    );
    assert_eq!(fixture::snapshot(w), sources);
}

#[test]
fn schema_seven_refresh_adds_filing_without_losing_history() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let exe = prepare_extraction(&f);
    let sources = fixture::snapshot(w);
    init_index(w, b, s).unwrap();
    seed_schema_four(&f);
    with_store(w, b, s, true, |db, version, _| {
        assert_eq!(version, 4);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        extraction::migrate(&tx)?;
        tx.execute_batch(EXTRACTION_SEARCH)?;
        Ok(tx.commit()?)
    })
    .unwrap();
    let view = crate::inspect_index(w, b, s).unwrap();
    let assertion = crate::assert_document(
        w,
        b,
        s,
        &view.generation,
        &[vec![crate::OccurrenceId(
            view.occurrences[0].occurrence_id.0.clone(),
        )]],
    )
    .unwrap();
    let attempt = crate::extract_scan(w, b, s, &extraction_request(&view, 0, &exe)).unwrap();
    assert_eq!(attempt.status, crate::ExtractionStatus::Succeeded);
    let pending =
        crate::prepare_sidecar_append(w, b, s, &append(&crate::capture_baseline(w, b).unwrap()))
            .unwrap();
    let before = f.snapshot();
    assert!(matches!(plan(w, b, s), Err(IndexError::NotRefreshed)));
    assert!(matches!(
        list_filing(w, b, s),
        Err(IndexError::NotRefreshed)
    ));
    assert!(matches!(
        approve_filing(w, b, s, &"0".repeat(64)),
        Err(IndexError::NotRefreshed)
    ));
    assert_eq!(f.snapshot(), before);
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 7);
    assert_eq!(
        search_index_with_extractions(w, b, s, "previous extraction")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 8);
    let after = crate::inspect_index(w, b, s).unwrap();
    assert_ne!(after.generation, view.generation);
    assert_eq!(
        after.occurrences[0].occurrence_id,
        view.occurrences[0].occurrence_id
    );
    assert_eq!(after.assertions, [assertion]);
    assert_eq!(
        crate::inspect_extraction_attempts(w, b, s).unwrap(),
        [attempt]
    );
    assert_eq!(
        crate::inspect_pending_append(w, b, s).unwrap(),
        Some(pending)
    );
    assert!(list_filing(w, b, s).unwrap().is_empty());
    assert_eq!(fixture::snapshot(w), sources);
}
