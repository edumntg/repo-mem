# repo-mem

**A Git- and AST-anchored local technical memory engine (SQLite WAL + FTS5 BM25 + `tree-sitter`) built exclusively for AI agents, written in Rust.**

> **For AI Agents:** See [`SKILL.md`](./SKILL.md) for compact, zero-fluff usage instructions.

---

## Why This Exists

AI coding agents suffer from a severe memory paradox across sessions, subagents, and context compactions:

1. **Bloated Static Rule Files (`AGENTS.md` / `CLAUDE.md`):** Dumping every repo gotcha, architecture note, and debugging lesson into static Markdown files wastes thousands of tokens on every turn—even when 98% of those notes are irrelevant to the current file.
2. **Silent Staleness:** Code evolves faster than notes. When `charge_card` changes its signature or `src/limits.rs` is moved, static notes quietly turn into dangerous misinformation that misleads agents.
3. **Heavy Vector Infrastructure:** Most agent memory systems require external embedding APIs, background vector DB daemons, or Python runtimes with hundreds of milliseconds of latency.

## The Solution

`repo-mem` is a single static-friendly Rust binary (zero external services, bundled SQLite WAL + FTS5 BM25 + `tree-sitter` AST hashing):

- **AST Symbol-Level Anchoring (`file.rs#SymbolId`):** Hashes only the anchored AST symbol's signature and body (Rust, Python, JS/TS/TSX, Go). Editing *other* functions in the same file keeps the memory **`stale: false`**, whereas modifying or deleting the anchored symbol immediately flags **`stale: true`** with the exact reason (`symbol_signature_changed`, `symbol_body_changed`, `symbol_deleted`, `file_deleted`, `lines_changed`) and current signature.
- **BM25 Recall & Pre-Edit Briefing (`recall`, `context`):** Retrieve only relevant memories for a query or target file/directory within a `--budget-tokens` record budget without cutting mid-record.
- **Full Lifecycle & Move Tracking (`update --reanchor`, `mv`, `delete`, `audit`):** Re-point anchors cleanly when files are moved/renamed, re-verify stale memories once checked, and audit repo-wide memory freshness (`exit 0` fresh, `exit 2` stale).
- **Git-Friendly JSONL Sync (`export`, `import`):** Version-control shared agent memories in `.repo-mem/memories.jsonl` without binary SQLite merge conflicts.

## Current behavior

`context path#symbol` now checks both the path and the symbol. Directory prefixes are literal, including `_` and `%`. Qualified suffixes respect `.` and `::` boundaries. Use `context .` for the whole repository. A bare symbol such as `context charge` searches across files when no matching path exists.

`--budget-tokens` uses four bytes per estimated token for serialized records, including escaped text and tags. An oversized record is skipped even in first place. Check `truncated` before interpreting an empty result. Freshness tracks the anchor itself, so changes in dependencies still need review.

**Verification** · 5 tests passed on macOS and Linux. [Regression cases](tests/reliability.rs) · [CI runs](https://github.com/edumntg/repo-mem/actions/workflows/test.yml)

## Measuring output

The static notes produced 53,602 bytes, targeted grep produced 112 and the verified file context produced 397. A targeted grep can be smaller when you know the exact phrase. Context also checks whether the anchored code changed.

These are sample output sizes from a macOS release build. The scripts use Python 3 to measure elapsed time and bytes, check exit codes and estimate tokens at four bytes each. Measure full tasks separately to evaluate cost or success rates. [Earlier measurements](https://github.com/edumntg/repo-mem/blob/b7a59b32ed2d44fdac1a4347dc531eb6fa97cd68/README.md#benchmarks-before-vs-after)

## Installation

Requires a current stable Rust toolchain. SQLite3 (with FTS5) and all `tree-sitter` grammars are compiled statically into the binary.

```bash
git clone https://github.com/edumntg/repo-mem.git
cd repo-mem

# Option A: install directly into Cargo's bin directory (~/.cargo/bin)
cargo install --path .

# Option B: build release binary and copy into PATH
cargo build --release
install -m 755 target/release/repo-mem ~/.local/bin/repo-mem

# Verify installation
repo-mem --version
```

## Usage

```bash
# 1. Store a symbol-anchored technical invariant
repo-mem add --id billing-cents --kind invariant \
  --title "Monetary amounts use i64 cents" \
  --body "charge_card expects integer minor units (cents), never f64." \
  --tags "billing,stripe" \
  --anchor "src/billing.rs#BillingService::charge_card" --json

# 2. Pre-edit context check before modifying a file or directory
repo-mem context src/billing.rs --budget-tokens 400 --json
repo-mem context 'src/billing.rs#BillingService::charge_card' --fresh-only --budget-tokens 200 --json

# 3. Ranked BM25 recall across the repository
repo-mem recall --query "Stripe cents" --fresh-only --budget-tokens 400 --json

# 4. Re-point anchors after moving a file, or re-verify after reviewing a code change
repo-mem mv src/billing.rs src/payments/billing.rs --json
repo-mem update billing-cents --reanchor --json

# 5. Audit all anchors against live code (exit 0 = all fresh, exit 2 = stale detected)
repo-mem audit --json

# 6. Export/import Git-friendly JSONL (.repo-mem/memories.jsonl)
repo-mem export --json
repo-mem import --json
```

## Testing & Verification

```bash
# Run integration tests (AST symbol/line/file anchors, staleness detection, BM25, mv, JSONL sync)
cargo test

# Run reproducible benchmarks (synthetic + real BurntSushi/ripgrep commit evolution)
./bench/benchmark.sh
./bench/benchmark_real.sh
```

## Integrating with AI Agents & Harnesses

### 1. Skills-Compatible Agents (Antigravity, Claude Code, Codex CLI)

Install [`SKILL.md`](./SKILL.md) into your agent's skills directory once `repo-mem` is on `PATH`:

```bash
# Antigravity
mkdir -p ~/.gemini/antigravity/skills/repo-mem && cp SKILL.md ~/.gemini/antigravity/skills/repo-mem/

# Claude Code
mkdir -p ~/.claude/skills/repo-mem && cp SKILL.md ~/.claude/skills/repo-mem/

# Codex CLI
mkdir -p ~/.codex/skills/repo-mem && cp SKILL.md ~/.codex/skills/repo-mem/
```

### 2. Instruction-File Harnesses (`AGENTS.md`, `CLAUDE.md`, Cursor, Windsurf, Cline)

Keep `AGENTS.md` tiny (~5 lines) and delegate domain knowledge to `repo-mem`:

```markdown
- Before editing any file, run `repo-mem context <file> --json` to check active invariants and gotchas.
- When you discover a non-obvious repo gotcha or architectural constraint, persist it with `repo-mem add --anchor <file#Symbol> ...`.
- If a recalled memory has `"stale": true`, verify the current code before relying on it and update via `repo-mem update <id> --reanchor`.
```

### 3. Custom Agent Harnesses (Python / TypeScript)

```python
import json, subprocess

def pre_edit_memories(file_path: str, budget_tokens: int = 400) -> dict:
    res = subprocess.run(
        ["repo-mem", "context", file_path, "--budget-tokens", str(budget_tokens), "--json"],
        capture_output=True, text=True, check=True,
    )
    return json.loads(res.stdout)
```
