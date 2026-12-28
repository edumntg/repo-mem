---
name: repo-mem
description: Git- and AST-anchored local technical memory for AI agents (SQLite WAL + FTS5 BM25 + tree-sitter staleness detection). Use to recall file/symbol invariants before editing and persist hard-won discoveries without bloating static rules files.
---

# repo-mem

Query and persist technical invariants, gotchas, decisions, and recipes anchored directly to files, AST symbols, or line ranges—with automatic staleness detection when code changes.

Use `context 'path#symbol'` to scope notes. If `truncated` is true, an oversized record may have been skipped.

## Commands

1. **Pre-edit context check** (run before modifying a file or module):
   ```bash
   repo-mem context <file-or-dir> --budget-tokens 400 --json
   ```
2. **BM25 ranked recall across memories** (auto-checks live AST/file staleness):
   ```bash
   repo-mem recall --query "auth token expiry" [--kind invariant|gotcha|decision|recipe|bugfix] [--fresh-only] --budget-tokens 500 --json
   ```
3. **Store or upsert an anchored memory**:
   ```bash
   # Anchor to an AST symbol (stays fresh when other functions in the file change!)
   repo-mem add --title "Amounts use integer cents" \
     --body "charge_card expects i64 cents, never f64 dollars." \
     --kind invariant --tags "billing,currency" \
     --anchor "src/billing.rs#charge_card" --json

   # Anchor to a whole file or line range (file.rs or file.rs:L10-L25)
   repo-mem add --id "redis-test-req" --title "Integration tests need local Redis" \
     --body "Start redis on :6379 before cargo test --test billing." \
     --kind recipe --anchor "tests/billing.rs" --json
   ```
4. **Update, re-verify anchor, move file anchors, or delete**:
   ```bash
   repo-mem update <id> [--body "..."] [--reanchor] --json
   repo-mem mv <old-file> <new-file> --json
   repo-mem delete <id> --json
   ```
5. **Audit staleness across the entire repository** (`exit 0` all fresh, `exit 2` stale found):
   ```bash
   repo-mem audit [--prune-stale] --json
   ```
6. **Git-friendly JSONL sync** (export/import `.repo-mem/memories.jsonl`):
   ```bash
   repo-mem export [--out .repo-mem/memories.jsonl] --json
   repo-mem import [--input .repo-mem/memories.jsonl] --json
   ```

Pass `--repo <dir>` to target another workspace or `--db <path>` for a custom SQLite path.
