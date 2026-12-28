use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use std::process::Command as StdCommand;
use tempfile::TempDir;

fn repo_mem_cmd() -> Command {
    Command::cargo_bin("repo-mem").unwrap()
}

fn git_init(dir: &std::path::Path) {
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test Agent"][..],
        &["config", "user.email", "agent@example.com"][..],
    ] {
        assert!(StdCommand::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
}

#[test]
fn symbol_anchor_stays_fresh_on_unrelated_edits_and_detects_sig_and_body_changes() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git_init(root);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/billing.rs"),
        r#"pub struct BillingService;

impl BillingService {
    pub fn charge_card(amount_cents: i64, currency: &str) -> bool {
        amount_cents > 0 && !currency.is_empty()
    }

    pub fn refund(tx_id: &str) -> bool {
        !tx_id.is_empty()
    }
}
"#,
    )
    .unwrap();

    // 1. Add memory anchored to BillingService::charge_card
    let add_out = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "add",
            "--id",
            "billing-cents",
            "--kind",
            "invariant",
            "--title",
            "Monetary amounts use i64 cents",
            "--body",
            "charge_card always expects integer minor units (cents), never f64.",
            "--tags",
            "billing,money",
            "--anchor",
            "src/billing.rs#BillingService::charge_card",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let av: serde_json::Value = serde_json::from_slice(&add_out).unwrap();
    assert_eq!(av["stale"], false);
    assert_eq!(av["anchor"], "src/billing.rs#BillingService::charge_card");

    // 2. Edit BillingService::refund in the SAME file -> charge_card memory MUST stay fresh!
    fs::write(
        root.join("src/billing.rs"),
        r#"pub struct BillingService;

impl BillingService {
    pub fn charge_card(amount_cents: i64, currency: &str) -> bool {
        amount_cents > 0 && !currency.is_empty()
    }

    pub fn refund(tx_id: &str, reason: &str) -> bool {
        !tx_id.is_empty() && !reason.is_empty()
    }

    pub fn extra_helper() -> i32 {
        99
    }
}
"#,
    )
    .unwrap();

    let ctx_out = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "context",
            "src/billing.rs",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let cv: serde_json::Value = serde_json::from_slice(&ctx_out).unwrap();
    assert_eq!(cv["memories"][0]["stale"], false);

    // 3. Edit BillingService::charge_card BODY -> flagged stale: symbol_body_changed
    fs::write(
        root.join("src/billing.rs"),
        r#"pub struct BillingService;

impl BillingService {
    pub fn charge_card(amount_cents: i64, currency: &str) -> bool {
        amount_cents >= 50 && currency == "USD"
    }
}
"#,
    )
    .unwrap();

    let body_check = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "get",
            "billing-cents",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let bv: serde_json::Value = serde_json::from_slice(&body_check).unwrap();
    assert_eq!(bv["stale"], true);
    assert_eq!(bv["stale_reason"], "symbol_body_changed");

    // 4. Edit BillingService::charge_card SIGNATURE -> flagged stale: symbol_signature_changed + current_signature
    fs::write(
        root.join("src/billing.rs"),
        r#"pub struct BillingService;

impl BillingService {
    pub fn charge_card(amount_dollars: f64, currency: &str) -> bool {
        amount_dollars > 0.0 && !currency.is_empty()
    }
}
"#,
    )
    .unwrap();

    let sig_check = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "get",
            "billing-cents",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let sv: serde_json::Value = serde_json::from_slice(&sig_check).unwrap();
    assert_eq!(sv["stale"], true);
    assert_eq!(sv["stale_reason"], "symbol_signature_changed");
    assert!(sv["current_signature"]
        .as_str()
        .unwrap()
        .contains("amount_dollars: f64"));

    // 5. Re-anchor & update body once agent reviews the change -> becomes fresh again!
    let upd_out = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "update",
            "billing-cents",
            "--body",
            "Updated in v2: charge_card now accepts f64 dollars.",
            "--reanchor",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let uv: serde_json::Value = serde_json::from_slice(&upd_out).unwrap();
    assert_eq!(uv["stale"], false);
}

#[test]
fn bm25_recall_punctuation_safety_polyglot_anchors_and_token_budget() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::write(
        root.join("worker.py"),
        "class QueueWorker:\n    def process_job(self, payload: dict) -> bool:\n        return True\n",
    )
    .unwrap();
    fs::write(
        root.join("auth.ts"),
        "export function verifyJwt(token: string): boolean {\n  return token.length > 10;\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("cache.go"),
        "package cache\n\ntype RedisCache struct{}\n\nfunc (r *RedisCache) Flush() error {\n\treturn nil\n}\n",
    )
    .unwrap();

    // Add polyglot memories + noise memories
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "add",
            "--id",
            "jwt-clock-skew",
            "--kind",
            "gotcha",
            "--title",
            "JWT verification allows 30s clock skew",
            "--tags",
            "auth,jwt,security",
            "--anchor",
            "auth.ts#verifyJwt",
            "--stdin",
        ])
        .write_stdin("verifyJwt must tolerate 30 seconds of NTP clock drift between edge nodes.")
        .assert()
        .success();

    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "add",
            "--id",
            "py-idempotency",
            "--kind",
            "invariant",
            "--title",
            "QueueWorker jobs are at-least-once",
            "--body",
            "process_job must be idempotent on duplicate job IDs.",
            "--tags",
            "queue,python",
            "--anchor",
            "worker.py#QueueWorker.process_job",
        ])
        .assert()
        .success();

    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "add",
            "--id",
            "go-redis-flush",
            "--kind",
            "recipe",
            "--title",
            "Flush test Redis between suites",
            "--body",
            "Call RedisCache.Flush in TestMain teardown.",
            "--tags",
            "redis,go",
            "--anchor",
            "cache.go#RedisCache.Flush",
        ])
        .assert()
        .success();

    for i in 0..20 {
        repo_mem_cmd()
            .args([
                "--repo",
                root.to_str().unwrap(),
                "add",
                "--title",
                &format!("Generic module note {}", i),
                "--body",
                &format!("Background architectural detail number {} with padding text for token budget testing.", i),
                "--tags",
                "misc",
            ])
            .assert()
            .success();
    }

    // 1. Query containing punctuation (`::`, `?`, `()`, `!`) succeeds cleanly and ranks JWT #1
    let rec_out = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "recall",
            "--query",
            "auth::verifyJwt? (clock drift)!",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let rv: serde_json::Value = serde_json::from_slice(&rec_out).unwrap();
    assert_eq!(rv["memories"][0]["id"], "jwt-clock-skew");
    assert_eq!(rv["memories"][0]["stale"], false);

    // 2. Strict token budget (`--budget-tokens 80`) caps output without cutting mid-record
    let bud_out = repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "list",
            "--budget-tokens",
            "80",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let bv: serde_json::Value = serde_json::from_slice(&bud_out).unwrap();
    assert_eq!(bv["truncated"], true);
    assert!(bv["emitted_count"].as_u64().unwrap() < bv["total_matches"].as_u64().unwrap());
}

#[test]
fn line_range_anchor_file_move_repointing_audit_export_import_and_delete() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/limits.rs"),
        "pub const MAX_CONN: usize = 128;\npub const MAX_BATCH: usize = 64;\npub const REGION: &str = \"eu\";\n",
    )
    .unwrap();

    // Anchor to specific lines L1-L2
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "add",
            "--id",
            "conn-limit-note",
            "--kind",
            "decision",
            "--title",
            "PgBouncer caps MAX_CONN at 128",
            "--body",
            "Do not raise MAX_CONN above 128 without updating pgbouncer.ini.",
            "--anchor",
            "src/limits.rs:L1-L2",
        ])
        .assert()
        .success();

    // Editing line 3 leaves L1-L2 fresh!
    fs::write(
        root.join("src/limits.rs"),
        "pub const MAX_CONN: usize = 128;\npub const MAX_BATCH: usize = 64;\npub const REGION: &str = \"us-east\";\n",
    )
    .unwrap();
    repo_mem_cmd()
        .args(["--repo", root.to_str().unwrap(), "audit", "--json"])
        .assert()
        .code(0);

    // Move file on disk -> audit detects `file_deleted` (exit 2)
    fs::create_dir_all(root.join("src/core")).unwrap();
    fs::rename(root.join("src/limits.rs"), root.join("src/core/limits.rs")).unwrap();

    repo_mem_cmd()
        .args(["--repo", root.to_str().unwrap(), "audit", "--json"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("file_deleted"));

    // Run `repo-mem mv` -> repoints anchor and audit exits 0!
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "mv",
            "src/limits.rs",
            "src/core/limits.rs",
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"updated_count\":1"));

    repo_mem_cmd()
        .args(["--repo", root.to_str().unwrap(), "audit", "--json"])
        .assert()
        .code(0);

    // Export to JSONL and import into a separate DB file, verifying FTS5 search works after import
    let jsonl_path = root.join("exported.jsonl");
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "export",
            "--out",
            jsonl_path.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"count\":1"));

    let second_db = root.join("cloned.db");
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "--db",
            second_db.to_str().unwrap(),
            "import",
            "--input",
            jsonl_path.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"count\":1"));

    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "--db",
            second_db.to_str().unwrap(),
            "recall",
            "--query",
            "PgBouncer",
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("conn-limit-note"));

    // Delete memory + prune test
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "delete",
            "conn-limit-note",
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"deleted\":true"));

    // Deleting again returns exit code 1
    repo_mem_cmd()
        .args([
            "--repo",
            root.to_str().unwrap(),
            "delete",
            "conn-limit-note",
        ])
        .assert()
        .code(1);
}
