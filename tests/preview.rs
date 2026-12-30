use milton::{CategoryProposal, Preview, PreviewError::*, preview_category};

#[test]
fn both_inputs_require_one_object_of_at_most_512_bytes() {
    let context = format!("{CONTEXT:512}");
    let candidate = format!("{ONE:512}");
    assert_eq!(
        preview_category(&context, &candidate).unwrap(),
        preview_category(CONTEXT, ONE).unwrap()
    );
    assert_eq!(
        preview_category(&(context + " "), NONE),
        Err(InvalidContext)
    );
    assert_eq!(
        preview_category(CONTEXT, &(candidate + " ")),
        Err(InvalidCandidate)
    );
    assert_eq!(preview_category(CONTEXT, "[1,true]"), Err(InvalidCandidate));
    let positional = format!(
        r#"[1,"{}","{}","{}",["invoice"]]"#,
        "a".repeat(32),
        "b".repeat(32),
        "c".repeat(64)
    );
    assert_eq!(preview_category(&positional, NONE), Err(InvalidContext));
}

const CONTEXT: &str = r#"{"version":1,"generation":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","occurrence_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","categories":["invoice","statement"]}"#;
const ONE: &str = r#"{"version":1,"category":"invoice","generation":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","occurrence_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"}"#;
const INPUT: &str = "7572a9ce779649d39f9a1483c79d8cfa548311bcb4219feb3ef137d3b337ce90";

const NONE: &str = r#"{"version":1,"none":true}"#;

#[test]
fn even_abstention_requires_a_valid_observation_and_category_list() {
    for (field, invalid) in [
        ("version", serde_json::json!([0, 2, 1.0, "1"])),
        (
            "generation",
            serde_json::json!(["a".repeat(31), "A".repeat(32)]),
        ),
        (
            "occurrence_id",
            serde_json::json!(["b".repeat(33), "g".repeat(32)]),
        ),
        (
            "sha256",
            serde_json::json!(["c".repeat(63), "C".repeat(64)]),
        ),
        (
            "categories",
            serde_json::json!([
                [],
                [""],
                ["a".repeat(33)],
                ["a", "a"],
                ["b", "a"],
                ["../invoice"],
                ["a", "b", "c", "d", "e", "f", "g", "h", "i"]
            ]),
        ),
    ] {
        let mut context: serde_json::Value = serde_json::from_str(CONTEXT).unwrap();
        for value in invalid.as_array().unwrap() {
            context[field] = value.clone();
            assert_eq!(
                preview_category(&context.to_string(), NONE),
                Err(InvalidContext),
                "{field}: {value}"
            );
        }
    }
    let max = CONTEXT.replace(
        r#""invoice","statement""#,
        &format!(r#""{}","b","c","d","e","f","g","h""#, "a".repeat(32)),
    );
    assert!(preview_category(&max, NONE).is_ok());
}

#[test]
fn only_explicit_abstention_returns_no_proposal() {
    assert_eq!(
        preview_category(CONTEXT, NONE).unwrap(),
        Preview {
            input_revision: INPUT.into(),
            proposal: None,
        }
    );
    for invalid in [
        r#"{"version":1}"#,
        r#"{"version":1,"none":false}"#,
        r#"{"version":2,"none":true}"#,
        r#"{"version":1,"none":true,"category":"invoice"}"#,
    ] {
        assert!(preview_category(CONTEXT, invalid).is_err());
    }
}

#[test]
fn rejects_missing_or_foreign_evidence_and_unassigned_categories() {
    let mut one: serde_json::Value = serde_json::from_str(ONE).unwrap();
    for (field, foreign) in [
        ("generation", "d".repeat(32)),
        ("occurrence_id", "e".repeat(32)),
        ("sha256", "f".repeat(64)),
        ("category", "receipt".into()),
    ] {
        let saved = one.as_object_mut().unwrap().remove(field).unwrap();
        assert_eq!(
            preview_category(CONTEXT, &one.to_string()),
            Err(InvalidCandidate)
        );
        one[field] = foreign.into();
        assert_eq!(
            preview_category(CONTEXT, &one.to_string()),
            Err(InvalidCandidate)
        );
        one[field] = saved;
    }
    for invalid in [
        ONE.replace(":1", ":2"),
        ONE.replace("invoice", "../invoice"),
        format!("[{ONE},{ONE}]"),
        format!("{ONE}{NONE}"),
    ] {
        assert_eq!(preview_category(CONTEXT, &invalid), Err(InvalidCandidate));
    }
}

#[test]
fn rejects_extra_authority_and_duplicate_keys_before_collapsing_json() {
    for field in [
        r#""version":1"#,
        r#""\u0076ersion":1"#,
        r#""approval":true"#,
        r#""execute":false"#,
        r#""path":"file""#,
        r#""revision":null"#,
        r#""input_revision":"fake""#,
    ] {
        let extra = |json: &str| json.replacen('{', &format!("{{{field},"), 1);
        assert_eq!(preview_category(&extra(CONTEXT), NONE), Err(InvalidContext));
        for candidate in [NONE, ONE] {
            assert_eq!(
                preview_category(CONTEXT, &extra(candidate)),
                Err(InvalidCandidate)
            );
        }
    }
}

#[test]
fn revision_tracks_values_not_json_formatting() {
    let preview = preview_category(CONTEXT, ONE).unwrap();
    let reordered = serde_json::from_str::<serde_json::Value>(CONTEXT)
        .unwrap()
        .to_string();
    assert_eq!(preview_category(&reordered, ONE).unwrap(), preview);
    let other = preview_category(CONTEXT, &ONE.replace("invoice", "statement")).unwrap();
    assert_eq!(preview.input_revision, other.input_revision);
    let revision = preview.proposal.unwrap().revision;
    assert_ne!(revision, other.proposal.unwrap().revision);
    let changed = preview_category(&CONTEXT.replace(r#","statement""#, ""), ONE).unwrap();
    assert_ne!(preview.input_revision, changed.input_revision);
    assert_ne!(revision, changed.proposal.unwrap().revision);
}

#[test]
fn proposal_pins_the_assigned_observation_and_category() {
    let expected = Preview {
        input_revision: INPUT.into(),
        proposal: Some(CategoryProposal {
            category: "invoice".into(),
            generation: milton::Generation("a".repeat(32)),
            occurrence_id: milton::OccurrenceId("b".repeat(32)),
            sha256: "c".repeat(64),
            revision: "2dd668ec2ba6045e350e0332defb64e79c205517ef95e31706870de1d2a379eb".into(),
        }),
    };
    assert_eq!(preview_category(CONTEXT, ONE).unwrap(), expected);
}
