use super::{Fixture, fixture, snapshot};
use rusqlite::Connection;
use serde_json::json;
use std::fs;

#[test]
fn rebuild_requires_exclusive_access_to_both_directories() {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    let before = f.snapshot();
    for path in [&f.workspace, &f.state] {
        let reader = fs::File::open(path).unwrap();
        reader.try_lock_shared().unwrap();
        let mut cmd = f.cli("rebuild");
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        super::error(super::watched(&mut cmd, |_| {}), "index_busy");
        assert_eq!(f.snapshot(), before);
    }
}

// Include retained identities with no current snapshot row.
fn records(f: &Fixture) -> Vec<Vec<rusqlite::types::Value>> {
    let db =
        Connection::open_with_flags(f.db(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = db.prepare(
        "SELECT ownership.*, occurrences.*, snapshot.* FROM ownership
         LEFT JOIN occurrences ON true LEFT JOIN snapshot USING(row_id) ORDER BY occurrences.row_id",
    ).unwrap();
    let columns = stmt.column_count();
    stmt.query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn rebuild_restores_ordered_hits_from_the_last_snapshot_only() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    f.valid("init");
    f.success("refresh", &[]);
    fs::remove_file(archive.join("nota.pdf")).unwrap();
    for sub in ["z", "a"] {
        let dir = archive.join(sub);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("réunion.pdf"), "original").unwrap();
        fs::write(dir.join("réunion.pdf.md"), "échéance").unwrap();
        // Allocate z's row before a's so row order is not search order.
        f.success("refresh", &[]);
    }
    let paths = f.hits("réunion");
    let text = f.hits("échéance");
    assert_eq!((paths.len(), text.len()), (2, 2));
    for (i, sub) in ["a", "z"].iter().enumerate() {
        let path = format!("archive/{sub}/réunion.pdf");
        let id = paths[i]["occurrence_id"].as_str().unwrap();
        for (hit, path_match) in [(&paths[i], true), (&text[i], false)] {
            assert_eq!(
                hit,
                &json!({"occurrence_id": id, "path": path,
                "sidecar": format!("{path}.md"), "path_match": path_match, "sidecar_match": !path_match})
            );
        }
    }
    assert_ne!(paths[0]["occurrence_id"], paths[1]["occurrence_id"]);
    let before = records(&f);
    fs::write(archive.join("a/réunion.pdf.md"), "pending").unwrap();
    let workspace = snapshot(&f.workspace);
    Connection::open(f.db())
        .unwrap()
        .execute_batch(
            "DELETE FROM terms;
             INSERT INTO terms(rowid, path, body)
             SELECT row_id, '', 'obsolete' FROM occurrences WHERE path='archive/a/réunion.pdf';",
        )
        .unwrap();
    let stale = f.snapshot();
    assert_eq!(f.hits("obsolete"), [text[0].clone()]);
    assert!(f.hits("réunion").is_empty());
    assert!(f.hits("échéance").is_empty());
    assert_eq!(f.snapshot(), stale);
    for _ in 0..2 {
        assert_eq!(f.success("rebuild", &[]), json!({"schema_version": 12}));
        assert!(f.hits("obsolete").is_empty());
        assert_eq!(f.hits("réunion"), paths);
        assert_eq!(f.hits("échéance"), text);
        assert!(f.hits("pending").is_empty());
        assert!(f.hits("nota").is_empty());
        assert_eq!(records(&f), before);
        assert_eq!(snapshot(&f.workspace), workspace);
    }
}
