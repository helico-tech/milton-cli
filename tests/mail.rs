use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use milton::{MailError, inspect_mail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::tempdir;

fn evidence(bytes: &[u8]) -> Value {
    use std::fmt::Write as _;
    let sha256 = Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        });
    json!({"size": bytes.len(), "sha256": sha256})
}

fn cli(path: &Path, json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_milton"));
    command
        .current_dir(path.parent().unwrap())
        .args(["mail", "inspect"]);
    if json {
        command.arg("--json");
    }
    command.arg(path.file_name().unwrap()).output().unwrap()
}

fn report(path: &Path, raw: &[u8]) -> Value {
    fs::write(path, raw).unwrap();
    let library = inspect_mail(path).unwrap();
    let output = cli(path, true);
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stderr.is_empty());
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cli, serde_json::to_value(library).unwrap());
    assert_eq!(cli["file"], evidence(raw));
    cli
}

fn multipart(subtype: &str, boundary: &str, parts: &[&str]) -> String {
    let mut raw = format!("Content-Type: multipart/{subtype}; boundary={boundary}\n\n");
    for part in parts {
        raw.push_str(&format!("--{boundary}\n{part}\n"));
    }
    raw.push_str(&format!("--{boundary}--\n"));
    raw
}

#[test]
fn plain_mail_preserves_repeated_and_missing_headers_and_does_not_write() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let lf = concat!(
        "From: =?ISO-8859-1?Q?Andr=E9?= <sender@example.test>\n",
        "To: recipient@example.test\nCc:\nCc: copy@example.test\n",
        "Subject: =?UTF-8?B?44GT44KT44Gr44Gh44Gv?=\n",
        "Subject: another\nDate: Fri, 1 Jan 2027 00:00:00 -0000\nMessage-ID: <sample@example.test>\n\n",
        "Private body text.\n"
    );
    for raw in [lf.to_owned(), lf.replace('\n', "\r\n")] {
        let result = report(&path, raw.as_bytes());
        assert_eq!(
            result["headers"],
            json!({
                "from": ["André <sender@example.test>"], "to": ["recipient@example.test"],
                "cc": ["", "copy@example.test"], "subject": ["こんにちは", "another"],
                "date": ["Fri, 1 Jan 2027 00:00:00 -0000"], "message_id": ["<sample@example.test>"]
            })
        );
        assert_eq!(result["has_text_body"], true);
        assert_eq!(result["has_html_body"], false);
        assert_eq!(result["parts"], json!([]));
        assert_eq!(result["problems"], json!([]));
        let output = cli(&path, false);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Subject: [\"こんにちは\", \"another\"]"));
        assert!(text.contains("Body: plain text yes; HTML no"));
        assert!(!text.contains("Private body text"));
        assert_eq!(fs::read(&path).unwrap(), raw.as_bytes());
        assert_eq!(
            fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>(),
            std::slice::from_ref(&path)
        );
    }
}

#[test]
fn decoded_parts_are_in_wire_order_and_keep_binary_bytes() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let alternatives = multipart(
        "alternative",
        "alt",
        &[
            "Content-Type: text/plain\n\nPlain text",
            "Content-Type: text/html\n\n<p>HTML text</p>",
        ],
    );
    let related = multipart(
        "related",
        "related",
        &[
            &alternatives,
            "Content-Type: image/png\nContent-Transfer-Encoding: base64\nContent-ID: <image@example.test>\n\nAP\n8K",
        ],
    );
    let raw = multipart(
        "mixed",
        "mixed",
        &[
            &related,
            concat!(
                "Content-Type: text/plain; charset=iso-8859-1\n",
                "Content-Disposition: attachment; filename*0*=utf-8''%C3%A9; filename*1*=t%C3%A9.txt\n",
                "Content-Transfer-Encoding: quoted-printable\n\n=00=E9=0D=0A=FF"
            ),
            "Content-Type: application/octet-stream\nContent-Disposition: attachment\n\n",
        ],
    );
    let result = report(&path, raw.replace('\n', "\r\n").as_bytes());
    assert_eq!(result["headers"]["date"], json!([]));
    assert_eq!(result["has_text_body"], true);
    assert_eq!(result["has_html_body"], true);
    assert_eq!(result["problems"], json!([]));
    assert_eq!(
        result["parts"],
        json!([
            {"position": [1,1,2], "name": null, "content_type": "image/png", "disposition": "inline", "content_id": "image@example.test", "decoded": evidence(&[0, 255, 10])},
            {"position": [1,2], "name": "été.txt", "content_type": "text/plain", "disposition": "attachment", "content_id": null, "decoded": evidence(&[0, 233, 13, 10, 255])},
            {"position": [1,3], "name": null, "content_type": "application/octet-stream", "disposition": "attachment", "content_id": null, "decoded": evidence(b"")}
        ])
    );
}

#[test]
fn legacy_multibyte_names_and_subjects_are_decoded() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let raw = concat!(
        "Subject: =?ISO-2022-JP?B?GyRCRnxLXDhsGyhC?=\n",
        "Content-Disposition: attachment; filename*=Shift_JIS''%93%FA%96%7B%8C%EA.txt\n\n",
        "bytes"
    );
    let result = report(&path, raw.as_bytes());
    assert_eq!(result["headers"]["subject"], json!(["日本語"]));
    assert_eq!(result["parts"][0]["name"], "日本語.txt");
}

#[test]
fn forwarded_message_has_its_own_digest_and_descendants() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let original = multipart(
        "mixed",
        "inner",
        &[
            "Content-Type: text/html\n\n<p>Only HTML</p>",
            "Content-Type: application/octet-stream\nContent-Disposition: attachment\nContent-Transfer-Encoding: base64\n\nAP8K",
        ],
    );
    let standalone = report(&path, original.as_bytes());
    assert_eq!(standalone["has_html_body"], true);
    assert_eq!(standalone["has_text_body"], false);
    for forwarded_part in [
        format!("Content-Type: message/rfc822\n\n{original}"),
        format!(
            "Content-Type: message/rfc822\nContent-Transfer-Encoding: quoted-printable\n\n{}",
            original.replace('=', "=3D")
        ),
    ] {
        let forwarded = multipart("mixed", "outer", &["\nOnly plain", &forwarded_part]);
        let result = report(&path, forwarded.as_bytes());
        assert_eq!(result["has_text_body"], true);
        assert_eq!(result["has_html_body"], false);
        assert_eq!(result["problems"], json!([]));
        let parts = result["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["content_type"], "message/rfc822");
        assert_eq!(parts[0]["position"], json!([1, 2]));
        assert_eq!(parts[0]["decoded"], evidence(original.as_bytes()));
        assert_eq!(parts[1]["position"], json!([1, 2, 1, 2]));
        assert_eq!(parts[1]["decoded"], standalone["parts"][0]["decoded"]);
    }
}

#[test]
fn odd_names_are_data_and_terminal_output_is_escaped() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let raw = concat!(
        "Subject: =?UTF-8?Q?S=1B=E2=80=AE=E2=80=8B?=\n",
        "Content-Disposition: attachment; filename=\"=?UTF-8?Q?../=1B=E2=80=AE=E2=80=8B.txt?=\"\n\n",
        "bytes"
    );
    let result = report(&path, raw.as_bytes());
    let name = "../\u{1b}\u{202e}\u{200b}.txt";
    assert_eq!(result["parts"][0]["name"], name);
    assert_eq!(result["parts"][0]["content_type"], Value::Null);
    assert_eq!(result["parts"][0]["decoded"], evidence(b"bytes"));
    for json in [true, false] {
        let output = cli(&path, json);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        for (c, escaped) in [
            ('\u{1b}', "001b"),
            ('\u{202e}', "202e"),
            ('\u{200b}', "200b"),
        ] {
            assert!(!text.contains(c));
            let escape = if json {
                format!("\\u{escaped}")
            } else {
                format!("\\u{{{}}}", escaped.trim_start_matches('0'))
            };
            assert!(text.contains(&escape));
        }
        assert!(text.contains("../"));
    }
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

fn both_line_endings(raw: &str) -> [String; 2] {
    [raw.to_owned(), raw.replace('\n', "\r\n")]
}

#[test]
fn skipped_header_lines_never_give_part_evidence() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let pdf = concat!(
        "Content-Type: application/pdf; name=a.pdf\n",
        "Content-Disposition: attachment; filename=a.pdf\n",
        "Content-Transfer-Encoding: base64\n",
        "JVBERi0xLjQg\n\n"
    );
    let csv = "Content-Disposition: attachment; filename=a.csv\nrow1,1\nrow2,2\n\nrow3,3";
    for (raw, positions) in [
        (
            multipart("mixed", "b", &[pdf, csv]),
            json!([[1, 1], [1, 2]]),
        ),
        (pdf.into(), json!([[1]])),
        (
            format!("Content-Type: message/rfc822\n\n{pdf}"),
            json!([[1], [1, 1]]),
        ),
        (
            format!(
                "Content-Type: message/rfc822\n\n{}",
                multipart("mixed", "b", &[pdf])
            ),
            json!([[1], [1, 1, 1]]),
        ),
    ] {
        for raw in both_line_endings(&raw) {
            let result = report(&path, raw.as_bytes());
            let problems = result["problems"].as_array().unwrap();
            for position in positions.as_array().unwrap() {
                assert!(
                    problems
                        .iter()
                        .any(|problem| problem["position"] == *position),
                    "{result}"
                );
                let part = result["parts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|part| part["position"] == *position)
                    .unwrap();
                assert_eq!(part["decoded"], Value::Null, "{result}");
            }
        }
    }
}

#[test]
fn lost_parts_outside_multipart_delimiters_are_reported() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let lost = "Content-Type: application/pdf\nContent-Disposition: attachment\n\nPDF\n";
    let text = "--b\n\ntext\n--b--\n";
    for body in [
        format!("{text}--b\n{lost}--b--\n"),
        format!("--wrong\n{lost}{text}"),
        format!("{text}{}", lost.to_ascii_lowercase()),
    ] {
        for raw in both_line_endings(&format!(
            "Content-Type: multipart/mixed; boundary=b\nContent-Disposition: attachment\n\n{body}"
        )) {
            let result = report(&path, raw.as_bytes());
            assert_eq!(
                result["problems"],
                json!([{"position": [1], "kind": "unexpected_multipart_content"}])
            );
            assert_eq!(result["parts"].as_array().unwrap().len(), 1);
            assert_eq!(result["parts"][0]["decoded"], Value::Null);
        }
    }
}

/// No listed part has a digest, and each has a problem at its own position.
fn assert_no_part_evidence(result: &Value) {
    let problems = result["problems"].as_array().unwrap();
    assert!(!problems.is_empty(), "{result}");
    for part in result["parts"].as_array().unwrap() {
        assert_eq!(part["decoded"], Value::Null, "{result}");
        assert!(
            problems.iter().any(|p| p["position"] == part["position"]),
            "{result}"
        );
    }
}

#[test]
fn separators_that_share_a_line_make_every_part_uncertain() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let file = "Content-Disposition: attachment\n\n";
    for (body, parts) in [
        (format!("--b\n\ntext\n--b-- zz\n--b\n{file}PDF\n--b--\n"), 0),
        (format!("--b\n{file}row1\n--b-- zz\nrow2\n--b--\n"), 1),
        (format!("--b\n{file}row1\n--b zz\n\nrow3\n--b--\n"), 1),
        (format!("--b\n{file}row1\n--b--o"), 1),
        (format!("--b zz\n{file}row1\n--b--\n"), 1),
        (format!("leading--b\n{file}x\n--b--\n"), 1),
        (format!("--b\n{file}x\n--b--\ntrailing\n--b--;\n"), 1),
        (format!("--b\n{file}row1\n--b--\u{c}\nrow2\n"), 1),
        (
            format!("--b\n{file}one\n--b\n{file}two--bX\n{file}guessed"),
            3,
        ),
        (
            format!(
                "--b\n{file}x\n--b\nContent-Type: message/rfc822\n\nSubject: s\n{file}y\n--b zz\n\nz\n--b--\n"
            ),
            3,
        ),
    ] {
        for raw in both_line_endings(&format!(
            "Content-Type: multipart/mixed; boundary=b\n\n{body}"
        )) {
            let result = report(&path, raw.as_bytes());
            assert_no_part_evidence(&result);
            assert_eq!(result["parts"].as_array().unwrap().len(), parts, "{result}");
            assert!(
                result["problems"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"position": [1], "kind": "uncertain_separator"}))
            );
        }
    }
}

#[test]
fn a_cut_encoded_forward_gives_no_evidence_for_its_contents() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let message = "Subject: enclosed\nContent-Disposition: attachment\n\n0123456789ABCDEF";
    // A multiple of three bytes, so the cut base64 is valid by itself.
    let kept = &message[..message.len() - message.len() % 3 - 3];
    for kind in ["message/rfc822", "message/global"] {
        for (encoding, encode) in [
            (
                "base64",
                (|text| encodify::base64::STANDARD.encode(text)) as fn(&str) -> String,
            ),
            ("quoted-printable", |text| text.replace('=', "=3D")),
        ] {
            let forward = |text| {
                format!(
                    "Content-Type: {kind}\nContent-Transfer-Encoding: {encoding}\n\n{}",
                    encode(text)
                )
            };
            let intact = report(
                &path,
                multipart("mixed", "b", &[&forward(message)]).as_bytes(),
            );
            assert_eq!(intact["problems"], json!([]));
            assert_eq!(intact["parts"][1]["decoded"], evidence(b"0123456789ABCDEF"));
            let cut = multipart("mixed", "b", &[&forward(kept)]);
            let cut = cut.strip_suffix("\n--b--\n").unwrap();
            for raw in [cut.to_owned(), multipart("mixed", "outer", &[cut])] {
                for raw in both_line_endings(&raw) {
                    let result = report(&path, raw.as_bytes());
                    assert_no_part_evidence(&result);
                    assert_eq!(result["parts"].as_array().unwrap().len(), 2, "{result}");
                }
            }
        }
    }
}

#[test]
fn repeated_mime_headers_list_only_the_ambiguous_part() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let attachment = "Content-Disposition: attachment\n\nPDF";
    let nested = multipart("mixed", "b", &[attachment]);
    for (raw, position) in [
        (nested.replacen("\n\n", "\nContent-Type: text/plain\n\n", 1), json!([1])),
        (nested.replacen("\n\n", "\nContent-Type:\n\n", 1), json!([1])),
        (nested.replacen("\n\n", "\ncontent-TYPE: multipart/mixed; boundary=b\n\n", 1), json!([1])),
        (multipart("mixed", "outer", &[&format!("Content-Type: message/rfc822\nContent-Type: text/plain\n\n{nested}")]), json!([1, 1])),
        ("Content-Disposition: attachment\nContent-Transfer-Encoding: base64\nContent-Transfer-Encoding: 7bit\n\naGVsbG8gd29ybGQ=".into(), json!([1])),
        ("Content-Disposition: attachment\nContent-Disposition: inline\n\nbytes".into(), json!([1])),
    ] {
        for raw in both_line_endings(&raw) {
            let result = report(&path, raw.as_bytes());
            assert_eq!(result["problems"], json!([{"position": position, "kind": "repeated_mime_header"}]));
            assert_eq!(result["parts"].as_array().unwrap().len(), 1);
            assert_eq!(result["parts"][0]["position"], position);
            assert_eq!(result["parts"][0]["decoded"], Value::Null);
            assert_eq!(result["has_text_body"], false);
            assert_eq!(result["has_html_body"], false);
        }
    }
}

#[test]
fn quoted_printable_transport_padding_is_not_body_data() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    for (wire, plain) in [
        ("line \t\nlast\n", "line\nlast\n"),
        ("ab= \t\ncd\n", "abcd\n"),
        ("x=20 \t", "x "),
    ] {
        for (wire, plain) in both_line_endings(wire)
            .into_iter()
            .zip(both_line_endings(plain))
        {
            let raw = format!(
                "Content-Disposition: attachment\nContent-Transfer-Encoding: quoted-printable\n\n{wire}"
            );
            let result = report(&path, raw.as_bytes());
            assert_eq!(result["problems"], json!([]));
            assert_eq!(result["parts"][0]["decoded"], evidence(plain.as_bytes()));
        }
    }
}

#[test]
fn intact_messages_have_no_problems() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    for (raw, empty_attachment) in [
        (
            "From: from@example.test\nDate: Thu, 01 Jan 2026 12:00:00 +0000\nSubject: Empty\n",
            false,
        ),
        ("X-Local: custom\nSubject: folded\n continues here\n", false),
        ("Subject: normal\n\nplain body\n", false),
        (
            "Content-Type: multipart/mixed; boundary=b\n\nThis is a multi-part message\n--b\n\nContent-Type: part of the body\n--b-- \t\n\nList footer\n--b-other\n",
            false,
        ),
        (
            "Content-Type: multipart/mixed; boundary=b\n\n--b\n--b--\n",
            false,
        ),
        (
            "Content-Type: multipart/mixed; boundary=b\n\n--b\n\ntext--bX\nmore--b\n--b--\n",
            false,
        ),
        (
            "Content-Type: multipart/mixed; boundary=b\n\n--b\nContent-Disposition: attachment; filename=empty.bin\n--b--\n",
            true,
        ),
    ] {
        for raw in both_line_endings(raw) {
            let result = report(&path, raw.as_bytes());
            assert_eq!(result["problems"], json!([]), "{raw:?}");
            if empty_attachment {
                assert_eq!(result["parts"][0]["decoded"], evidence(b""));
            }
        }
    }
}

#[test]
fn truncated_header_lines_and_content_without_a_separator_are_damaged() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    for raw in [
        "Content-Disposition: attachment\nSubject: cut",
        "Content-Disposition: attachment\nbody\n",
    ] {
        for raw in both_line_endings(raw) {
            let result = report(&path, raw.as_bytes());
            assert_eq!(
                result["problems"],
                json!([{"position": [1], "kind": "missing_header_separator"}])
            );
            assert_eq!(result["parts"][0]["decoded"], Value::Null);
        }
    }
}

#[test]
fn attached_multipart_does_not_contribute_to_body_flags() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let attached = multipart(
        "alternative",
        "alt",
        &[
            "Content-Type: text/plain\n\nplain",
            "Content-Type: text/html\n\n<p>html</p>",
        ],
    )
    .replacen("\n\n", "\nContent-Disposition: attachment\n\n", 1);
    for has_outer_body in [false, true] {
        let mut children = vec![attached.as_str()];
        if has_outer_body {
            children.push("\nouter body");
        }
        for raw in both_line_endings(&multipart("mixed", "b", &children)) {
            let result = report(&path, raw.as_bytes());
            assert_eq!(result["problems"], json!([]));
            assert_eq!(result["has_text_body"], has_outer_body);
            assert_eq!(result["has_html_body"], false);
            assert_eq!(result["parts"][0]["position"], json!([1, 1]));
            assert_eq!(result["parts"][0]["disposition"], "attachment");
        }
    }
}

#[test]
fn damaged_transfer_encoding_is_not_a_decoded_digest() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    for (encoding, bytes) in [
        ("base64", "AP!8K"),
        ("base64", "YQ"),
        ("base64", "YQ==Yg=="),
        ("base64", "YR=="),
        ("quoted-printable", "bad=GG"),
        ("quoted-printable", "end="),
        ("quoted-printable", "end=\r\n"),
        ("quoted-printable", "end= \t"),
        ("quoted-printable", "end= \t\r\n"),
    ] {
        let raw = format!(
            "Content-Disposition: attachment\nContent-Transfer-Encoding: {encoding}\n\n{bytes}"
        );
        let result = report(&path, raw.as_bytes());
        assert_eq!(
            result["problems"],
            json!([{"position": [1], "kind": "malformed_transfer_encoding"}]),
            "{encoding}: {bytes:?}"
        );
        assert_eq!(result["parts"][0]["decoded"], Value::Null);
    }
    let raw = b"Subject: damaged body\nContent-Transfer-Encoding: base64\n\na?";
    let result = report(&path, raw);
    assert_eq!(result["parts"], json!([]));
    assert_eq!(result["problems"][0]["kind"], "malformed_transfer_encoding");
}

#[test]
fn truncated_multipart_marks_both_container_and_last_part() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let raw = multipart(
        "mixed",
        "cut",
        &["Content-Disposition: attachment\n\nlast bytes"],
    );
    let cut = raw.strip_suffix("--cut--\n").unwrap();
    let result = report(&path, cut.as_bytes());
    assert_eq!(
        result["problems"],
        json!([
            {"position": [1], "kind": "unterminated_multipart"},
            {"position": [1,1], "kind": "missing_delimiter"}
        ])
    );
    assert_eq!(result["parts"][0]["decoded"], Value::Null);
    let output = cli(&path, false);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("[1] The multipart has no closing separator."));
    assert!(text.contains("[1, 1] The end of this part was not found."));
    let before_open = cut.split("--cut\n").next().unwrap();
    let result = report(&path, before_open.as_bytes());
    assert_eq!(result["problems"][0]["kind"], "unterminated_multipart");
}

#[test]
fn cut_attachment_marks_every_containing_forward() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let inner = multipart(
        "mixed",
        "inner",
        &["Content-Disposition: attachment\n\nPDF"],
    );
    let inner = inner.strip_suffix("--inner--\n").unwrap();
    let forwarded =
        format!("Content-Type: message/rfc822\n\nContent-Type: message/rfc822\n\n{inner}");
    let outer = multipart("mixed", "outer", &["\nplain", &forwarded]);
    for raw in [
        outer.clone(),
        outer.split("--outer--").next().unwrap().to_owned(),
    ] {
        for raw in both_line_endings(&raw) {
            let result = report(&path, raw.as_bytes());
            let parts = result["parts"].as_array().unwrap();
            let problems = result["problems"].as_array().unwrap();
            for (part, position) in
                parts
                    .iter()
                    .zip([json!([1, 2]), json!([1, 2, 1]), json!([1, 2, 1, 1, 1])])
            {
                assert_eq!(part["position"], position);
                assert_eq!(part["decoded"], Value::Null, "{result}");
                assert!(
                    problems
                        .iter()
                        .any(|problem| problem["position"] == position),
                    "{result}"
                );
            }
            assert_eq!(parts.len(), 3);
        }
    }
}

#[test]
fn a_forward_without_an_enclosing_delimiter_has_no_digest() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let raw = concat!(
        "Content-Type: multipart/mixed; boundary=b\n\n--b\n",
        "Content-Type: message/rfc822\n\n",
        "Content-Type: multipart/mixed; boundary=inner\n\n--inner\n\nBody\n--inner--\n"
    );
    for raw in both_line_endings(raw) {
        let result = report(&path, raw.as_bytes());
        assert_eq!(result["parts"][0]["position"], json!([1, 1]));
        assert_eq!(result["parts"][0]["decoded"], Value::Null);
        assert_eq!(
            result["problems"],
            json!([
                {"position": [1], "kind": "unterminated_multipart"},
                {"position": [1, 1], "kind": "missing_delimiter"}
            ])
        );
    }
}

fn refused(path: &Path, error: MailError, code: &str) {
    assert_eq!(inspect_mail(path).unwrap_err(), error);
    let result = cli(path, true);
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    let json: Value = serde_json::from_slice(&result.stderr).unwrap();
    assert_eq!(json["error"]["code"], code);
    assert_eq!(json["error"]["message"], error.to_string());
    let hint = match error {
        MailError::InvalidFile => "Check that the file exists and use its physical path",
        MailError::NotMessage => "Export one complete EML message",
        _ => "",
    };
    assert!(error.to_string().contains(hint));
    assert!(
        !String::from_utf8(result.stderr)
            .unwrap()
            .contains("private")
    );
}

#[test]
fn limits_refuse_instead_of_returning_partial_evidence() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("private.eml");
    let file = fs::File::create(&path).unwrap();
    file.set_len(50 * 1024 * 1024 + 1).unwrap();
    refused(&path, MailError::SizeLimit, "mail_size_limit");
    drop(file);
    let parts = multipart("mixed", "many", &vec!["\nx"; 1024]);
    fs::write(&path, parts).unwrap();
    refused(&path, MailError::PartLimit, "mail_part_limit");
    report(
        &path,
        multipart("mixed", "fits", &vec!["\nx"; 1023]).as_bytes(),
    );
    let mut nested = "\nx".to_owned();
    for level in 0..16 {
        nested = multipart("mixed", &format!("b{level}"), &[&nested]);
    }
    fs::write(&path, nested).unwrap();
    refused(&path, MailError::DepthLimit, "mail_depth_limit");
    let mut encoded = "Subject: innermost\n\nbody".to_owned();
    for _ in 0..5 {
        encoded = format!(
            "Content-Type: message/rfc822\nContent-Transfer-Encoding: base64\n\n{}",
            encodify::base64::STANDARD.encode(encoded)
        );
    }
    fs::write(&path, encoded).unwrap();
    refused(&path, MailError::DepthLimit, "mail_depth_limit");
    fs::write(&path, format!("Subject: {}\n\n", "x".repeat(1024 * 1024))).unwrap();
    refused(&path, MailError::HeaderLimit, "mail_header_limit");
}

#[test]
fn header_shaped_non_mail_is_refused() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("private.eml");
    for raw in [
        "name: Ada\nreservation: sample\n\n- first\n- second\n",
        "{\"kind\": \"fixture\",\"items\": [1,2]}\n",
        "not a field: value\nSubject: synthetic\n\n",
        "X-☃: value\nSubject: synthetic\n\n",
    ] {
        for raw in both_line_endings(raw) {
            fs::write(&path, raw).unwrap();
            refused(&path, MailError::NotMessage, "not_mail_message");
        }
    }
}

#[test]
fn refuses_non_messages_and_non_regular_inputs_privately() {
    let folder = tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let path = root.join("private.eml");
    for raw in [
        b"".as_slice(),
        b"private text\n\nmore",
        b"not a header\nSubject: private\n\n",
    ] {
        fs::write(&path, raw).unwrap();
        refused(&path, MailError::NotMessage, "not_mail_message");
    }
    let link = root.join("private-link.eml");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    refused(&link, MailError::InvalidFile, "mail_invalid_file");
    let dir = root.join("private-dir.eml");
    fs::create_dir(&dir).unwrap();
    refused(&dir, MailError::InvalidFile, "mail_invalid_file");
}

#[test]
fn deterministic_cuts_and_mutations_never_panic() {
    let folder = tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("sample.eml");
    let raw = multipart("mixed", "alter", &[
        "\nbody",
        "Content-Type: message/rfc822\n\nSubject: nested\n\nforward",
        "Content-Disposition: attachment; filename=test\nContent-Transfer-Encoding: base64\n\nAP8K",
    ]).into_bytes();
    let mut mutated = raw.clone();
    for (i, &byte) in raw.iter().enumerate() {
        fs::write(&path, &raw[..i]).unwrap();
        let _ = inspect_mail(&path);
        mutated[i] = byte ^ 0xff;
        fs::write(&path, &mutated).unwrap();
        let _ = inspect_mail(&path);
        mutated[i] = byte;
    }
}
