use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use repo_mem::store::{AddInput, MemoryStore, RecallReport, VerifiedMemory};
use serde::Serialize;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "repo-mem",
    version,
    about = "Git- and AST-anchored local technical memory engine (SQLite FTS5 BM25 + tree-sitter) built for AI agents"
)]
struct Cli {
    /// Repository root directory (defaults to git toplevel or current directory)
    #[arg(long, global = true)]
    repo: Option<PathBuf>,

    /// Custom SQLite database file path (defaults to <repo>/.repo-mem/memories.db)
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    /// Emit machine-readable compact JSON
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Store or upsert an atomic technical memory optionally anchored to a file, AST symbol, or line range
    Add {
        /// Optional deterministic ID for idempotent upserts
        #[arg(long)]
        id: Option<String>,
        /// Memory kind: invariant, gotcha, decision, recipe, bugfix, note
        #[arg(long, default_value = "note")]
        kind: String,
        /// Short high-signal summary
        #[arg(long)]
        title: String,
        /// Detailed explanation (or pass --stdin)
        #[arg(long)]
        body: Option<String>,
        /// Read memory body from stdin
        #[arg(long)]
        stdin: bool,
        /// Comma-separated or repeatable tags
        #[arg(long = "tags")]
        tags: Vec<String>,
        /// Anchor: `path/file.rs`, `path/file.rs#SymbolId`, or `path/file.rs:L10-L25`
        #[arg(long)]
        anchor: Option<String>,
    },
    /// BM25 ranked search across memories with live AST/file staleness verification
    Recall {
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        fresh_only: bool,
        #[arg(long)]
        stale_only: bool,
        #[arg(long, default_value_t = 15)]
        limit: usize,
        #[arg(long, default_value_t = 600)]
        budget_tokens: usize,
    },
    /// Proactive pre-edit briefing: recall all memories anchored to a file, directory, or symbol
    Context {
        /// Target file, directory, or `file#SymbolId`
        target: String,
        #[arg(long)]
        fresh_only: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long, default_value_t = 500)]
        budget_tokens: usize,
    },
    /// Get a single memory by ID with live staleness check
    Get {
        id: String,
    },
    /// List stored memories with optional filters
    List {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        fresh_only: bool,
        #[arg(long)]
        stale_only: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 1500)]
        budget_tokens: usize,
    },
    /// Update a memory's fields or re-verify (`--reanchor`) its anchor hash after inspecting code changes
    Update {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long = "tags")]
        tags: Option<Vec<String>>,
        #[arg(long)]
        anchor: Option<String>,
        /// Refresh anchor hash against current file/symbol state
        #[arg(long)]
        reanchor: bool,
    },
    /// Re-point all file/symbol/line anchors when a file is moved or renamed
    Mv {
        old_file: String,
        new_file: String,
    },
    /// Delete a memory by ID
    Delete {
        id: String,
    },
    /// Audit staleness of all anchored memories against the live working tree (`exit 2` if stale found)
    Audit {
        /// Automatically delete stale memories
        #[arg(long)]
        prune_stale: bool,
    },
    /// Export all memories to Git-friendly JSONL
    Export {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Import/merge memories from JSONL
    Import {
        #[arg(long)]
        input: Option<PathBuf>,
    },
}

#[derive(Serialize)]
struct DeleteOut {
    id: String,
    deleted: bool,
}

#[derive(Serialize)]
struct MvOut {
    old_file: String,
    new_file: String,
    updated_count: usize,
}

#[derive(Serialize)]
struct SyncOut {
    path: String,
    count: usize,
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("error: {:#}", err);
            std::process::exit(1);
        }
    }
}

fn resolve_repo_root(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(out) = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn run() -> Result<i32> {
    let cli = Cli::parse();
    let json = cli.json;
    let root = resolve_repo_root(cli.repo.as_deref());
    let store = MemoryStore::open(&root, cli.db.as_deref())?;
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    match cli.command {
        Commands::Add {
            id,
            kind,
            title,
            body,
            stdin,
            tags,
            anchor,
        } => {
            let resolved_body = if let Some(b) = body {
                b
            } else if stdin {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                bail!("Provide --body <text> or --stdin");
            };
            let vm = store.add_or_upsert(AddInput {
                id,
                kind,
                title,
                body: resolved_body,
                tags,
                anchor_spec: anchor,
            })?;
            emit_single(&mut out, &vm, json)?;
            out.flush()?;
            Ok(0)
        }
        Commands::Recall {
            query,
            kind,
            tag,
            fresh_only,
            stale_only,
            limit,
            budget_tokens,
        } => {
            let report = store.recall(
                query.as_deref(),
                kind.as_deref(),
                tag.as_deref(),
                fresh_only,
                stale_only,
                limit,
                budget_tokens,
            )?;
            emit_recall(&mut out, &report, json)?;
            out.flush()?;
            Ok(0)
        }
        Commands::Context {
            target,
            fresh_only,
            limit,
            budget_tokens,
        } => {
            let report = store.context_for_target(&target, fresh_only, limit, budget_tokens)?;
            emit_recall(&mut out, &report, json)?;
            out.flush()?;
            Ok(0)
        }
        Commands::Get { id } => {
            let vm = store.get_verified(&id)?;
            emit_single(&mut out, &vm, json)?;
            out.flush()?;
            Ok(0)
        }
        Commands::List {
            kind,
            tag,
            fresh_only,
            stale_only,
            limit,
            budget_tokens,
        } => {
            let report = store.recall(
                None,
                kind.as_deref(),
                tag.as_deref(),
                fresh_only,
                stale_only,
                limit,
                budget_tokens,
            )?;
            emit_recall(&mut out, &report, json)?;
            out.flush()?;
            Ok(0)
        }
        Commands::Update {
            id,
            title,
            body,
            kind,
            tags,
            anchor,
            reanchor,
        } => {
            let vm = store.update_memory(
                &id,
                title.as_deref(),
                body.as_deref(),
                kind.as_deref(),
                tags.as_deref(),
                anchor.as_deref(),
                reanchor,
            )?;
            emit_single(&mut out, &vm, json)?;
            out.flush()?;
            Ok(0)
        }
        Commands::Mv { old_file, new_file } => {
            let updated_count = store.repoint_moved_file(&old_file, &new_file)?;
            if json {
                serde_json::to_writer(
                    &mut out,
                    &MvOut {
                        old_file,
                        new_file,
                        updated_count,
                    },
                )?;
                writeln!(out)?;
            } else {
                writeln!(
                    out,
                    "repointed {} memories ({} -> {})",
                    updated_count, old_file, new_file
                )?;
            }
            out.flush()?;
            Ok(0)
        }
        Commands::Delete { id } => {
            let deleted = store.delete_memory(&id)?;
            if json {
                serde_json::to_writer(&mut out, &DeleteOut { id, deleted })?;
                writeln!(out)?;
            } else if deleted {
                writeln!(out, "deleted {}", id)?;
            } else {
                writeln!(out, "not found {}", id)?;
            }
            out.flush()?;
            Ok(if deleted { 0 } else { 1 })
        }
        Commands::Audit { prune_stale } => {
            let report = store.audit(prune_stale)?;
            let has_remaining_stale = report.stale > 0 && !prune_stale;
            if json {
                serde_json::to_writer(&mut out, &report)?;
                writeln!(out)?;
            } else {
                writeln!(
                    out,
                    "total={} fresh={} stale={} pruned={}",
                    report.total, report.fresh, report.stale, report.pruned
                )?;
                for m in &report.stale_memories {
                    writeln!(
                        out,
                        "  [STALE:{}] {} ({}) -> {}",
                        m.stale_reason.as_deref().unwrap_or("unknown"),
                        m.id,
                        m.anchor,
                        m.title
                    )?;
                }
            }
            out.flush()?;
            Ok(if has_remaining_stale { 2 } else { 0 })
        }
        Commands::Export { out: out_path } => {
            let target = out_path.unwrap_or_else(|| root.join(".repo-mem").join("memories.jsonl"));
            let count = store.export_jsonl(&target)?;
            if json {
                serde_json::to_writer(
                    &mut out,
                    &SyncOut {
                        path: target.display().to_string(),
                        count,
                    },
                )?;
                writeln!(out)?;
            } else {
                writeln!(out, "exported {} memories to {}", count, target.display())?;
            }
            out.flush()?;
            Ok(0)
        }
        Commands::Import { input } => {
            let target = input.unwrap_or_else(|| root.join(".repo-mem").join("memories.jsonl"));
            let count = store.import_jsonl(&target)?;
            if json {
                serde_json::to_writer(
                    &mut out,
                    &SyncOut {
                        path: target.display().to_string(),
                        count,
                    },
                )?;
                writeln!(out)?;
            } else {
                writeln!(out, "imported {} memories from {}", count, target.display())?;
            }
            out.flush()?;
            Ok(0)
        }
    }
}

fn emit_single(out: &mut impl Write, vm: &VerifiedMemory, json: bool) -> io::Result<()> {
    if json {
        serde_json::to_writer(&mut *out, vm)?;
        writeln!(out)?;
    } else {
        let status = if vm.stale {
            format!("STALE:{}", vm.stale_reason.as_deref().unwrap_or("changed"))
        } else {
            "FRESH".to_string()
        };
        let anchor_part = if vm.anchor.is_empty() {
            String::new()
        } else {
            format!(" @ {}", vm.anchor)
        };
        writeln!(
            out,
            "[{}|{}] {} ({}){}\n  {}",
            vm.kind, status, vm.title, vm.id, anchor_part, vm.body
        )?;
    }
    Ok(())
}

fn emit_recall(out: &mut impl Write, report: &RecallReport, json: bool) -> io::Result<()> {
    if json {
        serde_json::to_writer(&mut *out, report)?;
        writeln!(out)?;
    } else if report.memories.is_empty() {
        writeln!(out, "no matching memories")?;
    } else {
        for vm in &report.memories {
            emit_single(out, vm, false)?;
        }
    }
    Ok(())
}
