use assert_cmd::Command;
use serde_json::Value;
use std::{fs, path::Path};

fn call(root: &Path, args: &[&str]) -> Value {
    let result = Command::cargo_bin("repo-mem")
        .unwrap()
        .arg("--repo")
        .arg(root)
        .args(args)
        .arg("--json")
        .assert()
        .success();
    serde_json::from_slice(&result.get_output().stdout).unwrap()
}

fn add(root: &Path, id: &str, anchor: &str, body: &str) {
    call(
        root,
        &[
            "add", "--id", id, "--title", id, "--kind", "note", "--body", body, "--anchor", anchor,
        ],
    );
}

#[test]
fn context_scopes_symbols_and_treats_directory_names_literally() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for folder in ["a_b", "axb", "a%b"] {
        fs::create_dir(root.join(folder)).unwrap();
        let file = format!("{folder}/api.py");
        fs::write(
            root.join(&file),
            "def charge(): pass\ndef overcharge(): pass\n",
        )
        .unwrap();
        for name in ["charge", "overcharge"] {
            add(
                root,
                &format!("{folder}-{name}"),
                &format!("{file}#{name}"),
                "units",
            );
        }
    }
    for folder in ["a_b", "a%b"] {
        assert_eq!(call(root, &["context", folder])["total_matches"], 2);
    }
    assert_eq!(call(root, &["context", "charge"])["total_matches"], 3);
    fs::create_dir(root.join("charge")).unwrap();
    assert_eq!(call(root, &["context", "charge"])["total_matches"], 0);
    let item = call(root, &["context", "a_b/api.py#charge"]);
    assert_eq!(item["total_matches"], 1);
    assert_eq!(item["memories"][0]["anchor"], "a_b/api.py#charge");
    assert_eq!(
        call(root, &["context", "missing.py#charge"])["total_matches"],
        0
    );
    assert_eq!(call(root, &["context", "."])["total_matches"], 6);
}

#[test]
fn oversized_first_memory_cannot_bypass_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.py"), "x = 1").unwrap();
    add(root, "big", "a.py", &"🚦".repeat(900));
    for budget in ["0", "50"] {
        let result = call(root, &["context", "a.py", "--budget-tokens", budget]);
        assert_eq!(result["total_matches"], 1);
        assert_eq!(result["emitted_count"], 0);
        assert_eq!(result["truncated"], true);
    }
}
