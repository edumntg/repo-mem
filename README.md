# repo-mem

**A Git- and AST-anchored local technical memory engine (SQLite FTS5 BM25 + `tree-sitter`) built exclusively for AI agents, written in Rust.**

> **For AI Agents:** See [`SKILL.md`](./SKILL.md) for compact, zero-fluff usage instructions.

---

## Why This Exists

AI coding agents suffer from a severe memory paradox across sessions, subagents, and context compactions:

1. **Bloated Static Rule Files (`AGENTS.md` / `CLAUDE.md`):** Dumping every repo gotcha, architecture note, and debugging lesson into static Markdown files wastes thousands of tokens on every turn—even when 95% of those notes are irrelevant to the current file.
2. **Silent Staleness:** Code evolves faster than notes. When `charge_card` changes its signature or `src/auth.rs` is refactored, static notes quietly turn into dangerous misinformation that misleads agents.
3. **Heavy Vector Infrastructure:** Most agent memory systems require external embedding APIs, background vector DB daemons, or Python runtimes with hundreds of milliseconds of latency.

## The Solution

`repo-mem` is a single static-friendly Rust binary (< 5 ms latency, zero external services, bundled SQLite WAL + FTS5 BM25 + `tree-sitter` AST hashing):

- **AST Symbol-Level Anchoring (`file.rs#SymbolId`):** Hashes only the anchored AST symbol's signature and body (Rust, Python, JS/TS/TSX, Go). Editing *other* functions in the same file keeps the memory **`stale: false`**, whereas modifying or deleting the anchored symbol immediately flags **`stale: true`** with the exact reason (`symbol_signature_changed`, `symbol_body_changed`, `symbol_deleted`, `file_deleted`, `lines_changed`).
- **Sub-5ms BM25 Recall & Pre-Edit Briefing (`recall`, `context`):** Retrieve only relevant memories for a query or target file/directory under a strict `--budget-tokens` cap.
- **Full Lifecycle & Move Tracking (`update --reanchor`, `mv`, `delete`, `audit`):** Re-point anchors cleanly when files are moved/renamed, re-verify stale memories once checked, and audit repo-wide memory freshness in parallel.
- **Git-Friendly JSONL Sync (`export`, `import`):** Version-control shared agent memories in `.repo-mem/memories.jsonl` without binary SQLite merge conflicts.
