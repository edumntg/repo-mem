use crate::anchor::{
    capture_anchor, fnv1a_hex, normalize_rel_path, AnchorSnapshot, VerificationCache,
};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub anchor: String,
    pub anchor_kind: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub file_path: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub symbol_id: String,
    #[serde(skip_serializing_if = "is_zero", default)]
    pub start_line: usize,
    #[serde(skip_serializing_if = "is_zero", default)]
    pub end_line: usize,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub sig_hash: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub content_hash: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub recorded_signature: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub git_commit: String,
    pub updated_at: u64,
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedMemory {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub anchor: String,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallReport {
    pub total_matches: usize,
    pub emitted_count: usize,
    pub stale_count: usize,
    pub emitted_tokens_est: usize,
    pub truncated: bool,
    pub memories: Vec<VerifiedMemory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub total: usize,
    pub fresh: usize,
    pub stale: usize,
    pub pruned: usize,
    pub stale_memories: Vec<VerifiedMemory>,
}

#[derive(Debug, Clone)]
pub struct AddInput {
    pub id: Option<String>,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub anchor_spec: Option<String>,
}

pub struct MemoryStore {
    conn: Connection,
    repo_root: PathBuf,
}

impl MemoryStore {
    pub fn open(repo_root: &Path, custom_db: Option<&Path>) -> Result<Self> {
        let db_path = match custom_db {
            Some(p) => p.to_path_buf(),
            None => repo_root.join(".repo-mem").join("memories.db"),
        };
        if let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create '{}'", parent.display()))?;
        }
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Failed to open SQLite DB '{}'", db_path.display()))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;

             CREATE TABLE IF NOT EXISTS memories (
                 rowid INTEGER PRIMARY KEY AUTOINCREMENT,
                 id TEXT NOT NULL UNIQUE,
                 kind TEXT NOT NULL,
                 title TEXT NOT NULL,
                 body TEXT NOT NULL,
                 tags TEXT NOT NULL,
                 anchor_raw TEXT NOT NULL,
                 anchor_kind TEXT NOT NULL,
                 file_path TEXT NOT NULL,
                 symbol_id TEXT NOT NULL,
                 start_line INTEGER NOT NULL,
                 end_line INTEGER NOT NULL,
                 sig_hash TEXT NOT NULL,
                 content_hash TEXT NOT NULL,
                 recorded_signature TEXT NOT NULL,
                 git_commit TEXT NOT NULL,
                 updated_at INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_memories_file ON memories(file_path);
             CREATE INDEX IF NOT EXISTS idx_memories_kind ON memories(kind);

             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                 title,
                 tags,
                 anchor_raw,
                 body,
                 content='memories',
                 content_rowid='rowid',
                 tokenize='porter unicode61'
             );

             CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                 INSERT INTO memories_fts(rowid, title, tags, anchor_raw, body)
                 VALUES (new.rowid, new.title, new.tags, new.anchor_raw, new.body);
             END;

             CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, title, tags, anchor_raw, body)
                 VALUES ('delete', old.rowid, old.title, old.tags, old.anchor_raw, old.body);
             END;

             CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, title, tags, anchor_raw, body)
                 VALUES ('delete', old.rowid, old.title, old.tags, old.anchor_raw, old.body);
                 INSERT INTO memories_fts(rowid, title, tags, anchor_raw, body)
                 VALUES (new.rowid, new.title, new.tags, new.anchor_raw, new.body);
             END;",
        )?;

        Ok(Self {
            conn,
            repo_root: repo_root.to_path_buf(),
        })
    }

    pub fn add_or_upsert(&self, input: AddInput) -> Result<VerifiedMemory> {
        if input.title.trim().is_empty() {
            bail!("Memory --title cannot be empty");
        }
        if input.body.trim().is_empty() {
            bail!("Memory --body cannot be empty");
        }

        let snap = capture_anchor(&self.repo_root, input.anchor_spec.as_deref())?;
        let now = now_secs();
        let id = input.id.unwrap_or_else(|| {
            let seed = format!("{}|{}|{}", input.title.trim(), snap.anchor_raw, input.kind);
            format!("mem-{}", &fnv1a_hex(seed.as_bytes())[..10])
        });
        let tags_joined = normalize_tags(&input.tags).join(",");

        self.conn.execute(
            "INSERT INTO memories (
                id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                title = excluded.title,
                body = excluded.body,
                tags = excluded.tags,
                anchor_raw = excluded.anchor_raw,
                anchor_kind = excluded.anchor_kind,
                file_path = excluded.file_path,
                symbol_id = excluded.symbol_id,
                start_line = excluded.start_line,
                end_line = excluded.end_line,
                sig_hash = excluded.sig_hash,
                content_hash = excluded.content_hash,
                recorded_signature = excluded.recorded_signature,
                git_commit = excluded.git_commit,
                updated_at = excluded.updated_at",
            params![
                id,
                input.kind.trim(),
                input.title.trim(),
                input.body.trim(),
                tags_joined,
                snap.anchor_raw,
                snap.anchor_kind,
                snap.file_path,
                snap.symbol_id,
                snap.start_line as i64,
                snap.end_line as i64,
                snap.sig_hash,
                snap.content_hash,
                snap.recorded_signature,
                snap.git_commit,
                now as i64,
            ],
        )?;

        self.get_verified(&id)
    }

    pub fn get_record(&self, id: &str) -> Result<MemoryRecord> {
        self.conn
            .query_row(
                "SELECT id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                        start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
                 FROM memories WHERE id = ?1",
                params![id],
                row_to_record,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Memory '{}' not found", id))
    }

    pub fn get_verified(&self, id: &str) -> Result<VerifiedMemory> {
        let rec = self.get_record(id)?;
        let mut cache = VerificationCache::new();
        Ok(verify_record(&self.repo_root, rec, None, &mut cache))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_memory(
        &self,
        id: &str,
        title: Option<&str>,
        body: Option<&str>,
        kind: Option<&str>,
        tags: Option<&[String]>,
        new_anchor: Option<&str>,
        reanchor: bool,
    ) -> Result<VerifiedMemory> {
        let existing = self.get_record(id)?;
        let next_title = title.unwrap_or(&existing.title);
        let next_body = body.unwrap_or(&existing.body);
        let next_kind = kind.unwrap_or(&existing.kind);
        let next_tags_vec = tags
            .map(normalize_tags)
            .unwrap_or_else(|| existing.tags.clone());
        let next_tags_str = next_tags_vec.join(",");

        let snap = if let Some(a) = new_anchor {
            capture_anchor(&self.repo_root, Some(a))?
        } else if reanchor && !existing.anchor.is_empty() {
            capture_anchor(&self.repo_root, Some(&existing.anchor))?
        } else {
            record_to_snapshot(&existing)
        };

        self.conn.execute(
            "UPDATE memories SET
                kind = ?2, title = ?3, body = ?4, tags = ?5,
                anchor_raw = ?6, anchor_kind = ?7, file_path = ?8, symbol_id = ?9,
                start_line = ?10, end_line = ?11, sig_hash = ?12, content_hash = ?13,
                recorded_signature = ?14, git_commit = ?15, updated_at = ?16
             WHERE id = ?1",
            params![
                id,
                next_kind.trim(),
                next_title.trim(),
                next_body.trim(),
                next_tags_str,
                snap.anchor_raw,
                snap.anchor_kind,
                snap.file_path,
                snap.symbol_id,
                snap.start_line as i64,
                snap.end_line as i64,
                snap.sig_hash,
                snap.content_hash,
                snap.recorded_signature,
                snap.git_commit,
                now_secs() as i64,
            ],
        )?;

        self.get_verified(id)
    }

    pub fn delete_memory(&self, id: &str) -> Result<bool> {
        let changed = self
            .conn
            .execute("DELETE FROM memories WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// Re-point all memories anchored to `old_file` onto `new_file` and refresh their hashes.
    pub fn repoint_moved_file(&self, old_raw: &str, new_raw: &str) -> Result<usize> {
        let old_rel = normalize_rel_path(&self.repo_root, old_raw);
        let new_rel = normalize_rel_path(&self.repo_root, new_raw);

        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                    start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
             FROM memories WHERE file_path = ?1",
        )?;
        let records: Vec<MemoryRecord> = stmt
            .query_map(params![old_rel], row_to_record)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let mut updated = 0usize;
        for rec in records {
            let new_spec = match rec.anchor_kind.as_str() {
                "symbol" => format!("{}#{}", new_rel, rec.symbol_id),
                "lines" => format!("{}:L{}-L{}", new_rel, rec.start_line, rec.end_line),
                _ => new_rel.clone(),
            };
            self.update_memory(&rec.id, None, None, None, None, Some(&new_spec), true)?;
            updated += 1;
        }
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recall(
        &self,
        query: Option<&str>,
        kind: Option<&str>,
        tag: Option<&str>,
        fresh_only: bool,
        stale_only: bool,
        limit: usize,
        budget_tokens: usize,
    ) -> Result<RecallReport> {
        let raw_candidates: Vec<(MemoryRecord, Option<f64>)> =
            if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
                let fts_q = build_safe_fts_query(q);
                if fts_q.is_empty() {
                    Vec::new()
                } else {
                    let mut stmt = self.conn.prepare(
                        "SELECT m.id, m.kind, m.title, m.body, m.tags, m.anchor_raw, m.anchor_kind,
                                m.file_path, m.symbol_id, m.start_line, m.end_line, m.sig_hash,
                                m.content_hash, m.recorded_signature, m.git_commit, m.updated_at,
                                -bm25(memories_fts, 10.0, 6.0, 4.0, 1.0) AS score
                         FROM memories_fts
                         JOIN memories m ON m.rowid = memories_fts.rowid
                         WHERE memories_fts MATCH ?1
                         ORDER BY score DESC, m.updated_at DESC
                         LIMIT ?2",
                    )?;
                    let rows = stmt.query_map(params![fts_q, (limit * 4).max(40) as i64], |r| {
                        let rec = row_to_record(r)?;
                        let sc: f64 = r.get(16)?;
                        Ok((rec, Some((sc * 100.0).round() / 100.0)))
                    })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                }
            } else {
                let mut stmt = self.conn.prepare(
                    "SELECT id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                            start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
                     FROM memories
                     ORDER BY updated_at DESC",
                )?;
                let rows = stmt.query_map([], |r| Ok((row_to_record(r)?, None)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

        self.filter_and_budget(
            raw_candidates,
            kind,
            tag,
            fresh_only,
            stale_only,
            limit,
            budget_tokens,
        )
    }

    /// Resolve paths literally, with a bare-symbol fallback when no path matches.
    pub fn context_for_target(
        &self,
        target: &str,
        fresh_only: bool,
        limit: usize,
        budget_tokens: usize,
    ) -> Result<RecallReport> {
        let (file_part, sym_filter) = match target.split_once('#') {
            Some((f, s)) => (f, Some(s.trim())),
            None => (target, None),
        };
        let norm_path = normalize_rel_path(&self.repo_root, file_part.trim_end_matches('/'));
        if sym_filter == Some("") {
            bail!("Expected a symbol after '#'");
        }
        let is_root = norm_path.is_empty() || norm_path == ".";
        // instr performs literal, case-sensitive prefix matching, even for '%' and '_'.
        let dir_prefix = format!("{}/", norm_path);
        let allow_bare = sym_filter.is_none()
            && !target.contains('/')
            && !self.repo_root.join(&norm_path).exists();

        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                    start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
             FROM memories
             WHERE ?3 OR file_path = ?1 OR instr(file_path, ?2) = 1
                OR (?4 AND symbol_id = ?1 AND NOT EXISTS (
                     SELECT 1 FROM memories WHERE file_path = ?1 OR instr(file_path, ?2) = 1
                ))
             ORDER BY updated_at DESC, id ASC",
        )?;
        let rows = stmt.query_map(params![norm_path, dir_prefix, is_root, allow_bare], |r| {
            Ok((row_to_record(r)?, None))
        })?;
        let mut candidates: Vec<(MemoryRecord, Option<f64>)> =
            rows.collect::<rusqlite::Result<Vec<_>>>()?;

        if let Some(sf) = sym_filter {
            candidates.retain(|(rec, _)| {
                rec.symbol_id == sf
                    || rec
                        .symbol_id
                        .strip_suffix(sf)
                        .is_some_and(|prefix| prefix.ends_with('.') || prefix.ends_with("::"))
            });
        }

        self.filter_and_budget(candidates, None, None, fresh_only, false, limit, budget_tokens)
    }

    #[allow(clippy::too_many_arguments)]
    fn filter_and_budget(
        &self,
        candidates: Vec<(MemoryRecord, Option<f64>)>,
        kind: Option<&str>,
        tag: Option<&str>,
        fresh_only: bool,
        stale_only: bool,
        limit: usize,
        budget_tokens: usize,
    ) -> Result<RecallReport> {
        let mut cache = VerificationCache::new();
        let tag_lc = tag.map(|t| t.to_ascii_lowercase());

        let mut verified_all = Vec::new();
        for (rec, score) in candidates {
            if let Some(k) = kind {
                if !rec.kind.eq_ignore_ascii_case(k) {
                    continue;
                }
            }
            if let Some(ref t_lc) = tag_lc {
                if !rec.tags.iter().any(|t| t.to_ascii_lowercase() == *t_lc) {
                    continue;
                }
            }
            let vm = verify_record(&self.repo_root, rec, score, &mut cache);
            if fresh_only && vm.stale {
                continue;
            }
            if stale_only && !vm.stale {
                continue;
            }
            verified_all.push(vm);
        }

        let total_matches = verified_all.len();
        let max_bytes = budget_tokens.saturating_mul(4);
        let mut used_bytes = 0usize;
        let mut truncated = false;
        let mut selected = Vec::new();

        for vm in verified_all {
            if selected.len() >= limit {
                truncated = true;
                break;
            }
            // Charge the serialized record including tags, escaping and stale diagnostics.
            let bytes = serde_json::to_vec(&vm)?.len() + usize::from(!selected.is_empty());
            if bytes > max_bytes - used_bytes {
                truncated = true;
                continue;
            }
            used_bytes += bytes;
            selected.push(vm);
        }

        let stale_count = selected.iter().filter(|m| m.stale).count();
        Ok(RecallReport {
            total_matches,
            emitted_count: selected.len(),
            stale_count,
            emitted_tokens_est: used_bytes.div_ceil(4),
            truncated,
            memories: selected,
        })
    }

    pub fn audit(&self, prune_stale: bool) -> Result<AuditReport> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                    start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
             FROM memories ORDER BY file_path ASC, id ASC",
        )?;
        let records: Vec<MemoryRecord> = stmt
            .query_map([], row_to_record)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let total = records.len();
        let mut cache = VerificationCache::new();
        let mut stale_memories = Vec::new();

        for rec in records {
            let vm = verify_record(&self.repo_root, rec, None, &mut cache);
            if vm.stale {
                stale_memories.push(vm);
            }
        }

        let stale = stale_memories.len();
        let fresh = total.saturating_sub(stale);
        let mut pruned = 0usize;

        if prune_stale && !stale_memories.is_empty() {
            let tx = self.conn.unchecked_transaction()?;
            for sm in &stale_memories {
                pruned += tx.execute("DELETE FROM memories WHERE id = ?1", params![sm.id])?;
            }
            tx.commit()?;
        }

        Ok(AuditReport {
            total,
            fresh,
            stale,
            pruned,
            stale_memories,
        })
    }

    pub fn export_jsonl(&self, out_path: &Path) -> Result<usize> {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                    start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
             FROM memories ORDER BY id ASC",
        )?;
        let records: Vec<MemoryRecord> = stmt
            .query_map([], row_to_record)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let file = File::create(out_path)
            .with_context(|| format!("Failed to create '{}'", out_path.display()))?;
        let mut writer = BufWriter::new(file);
        for r in &records {
            serde_json::to_writer(&mut writer, r)?;
            writeln!(writer)?;
        }
        writer.flush()?;
        Ok(records.len())
    }

    pub fn import_jsonl(&self, in_path: &Path) -> Result<usize> {
        let file = File::open(in_path)
            .with_context(|| format!("Failed to open '{}'", in_path.display()))?;
        let reader = BufReader::new(file);
        let tx = self.conn.unchecked_transaction()?;
        let mut count = 0usize;

        for line in reader.lines() {
            let l = line?;
            if l.trim().is_empty() {
                continue;
            }
            let r: MemoryRecord = serde_json::from_str(&l)
                .with_context(|| format!("Invalid JSONL record in '{}'", in_path.display()))?;
            let tags_joined = r.tags.join(",");
            tx.execute(
                "INSERT INTO memories (
                    id, kind, title, body, tags, anchor_raw, anchor_kind, file_path, symbol_id,
                    start_line, end_line, sig_hash, content_hash, recorded_signature, git_commit, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(id) DO UPDATE SET
                    kind = excluded.kind,
                    title = excluded.title,
                    body = excluded.body,
                    tags = excluded.tags,
                    anchor_raw = excluded.anchor_raw,
                    anchor_kind = excluded.anchor_kind,
                    file_path = excluded.file_path,
                    symbol_id = excluded.symbol_id,
                    start_line = excluded.start_line,
                    end_line = excluded.end_line,
                    sig_hash = excluded.sig_hash,
                    content_hash = excluded.content_hash,
                    recorded_signature = excluded.recorded_signature,
                    git_commit = excluded.git_commit,
                    updated_at = excluded.updated_at",
                params![
                    r.id,
                    r.kind,
                    r.title,
                    r.body,
                    tags_joined,
                    r.anchor,
                    r.anchor_kind,
                    r.file_path,
                    r.symbol_id,
                    r.start_line as i64,
                    r.end_line as i64,
                    r.sig_hash,
                    r.content_hash,
                    r.recorded_signature,
                    r.git_commit,
                    r.updated_at as i64,
                ],
            )?;
            count += 1;
        }

        tx.commit()?;
        Ok(count)
    }
}

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let tags_raw: String = r.get(4)?;
    let tags: Vec<String> = if tags_raw.is_empty() {
        Vec::new()
    } else {
        tags_raw.split(',').map(|s| s.to_string()).collect()
    };
    Ok(MemoryRecord {
        id: r.get(0)?,
        kind: r.get(1)?,
        title: r.get(2)?,
        body: r.get(3)?,
        tags,
        anchor: r.get(5)?,
        anchor_kind: r.get(6)?,
        file_path: r.get(7)?,
        symbol_id: r.get(8)?,
        start_line: r.get::<_, i64>(9)? as usize,
        end_line: r.get::<_, i64>(10)? as usize,
        sig_hash: r.get(11)?,
        content_hash: r.get(12)?,
        recorded_signature: r.get(13)?,
        git_commit: r.get(14)?,
        updated_at: r.get::<_, i64>(15)? as u64,
    })
}

fn record_to_snapshot(rec: &MemoryRecord) -> AnchorSnapshot {
    AnchorSnapshot {
        anchor_raw: rec.anchor.clone(),
        anchor_kind: rec.anchor_kind.clone(),
        file_path: rec.file_path.clone(),
        symbol_id: rec.symbol_id.clone(),
        start_line: rec.start_line,
        end_line: rec.end_line,
        sig_hash: rec.sig_hash.clone(),
        content_hash: rec.content_hash.clone(),
        recorded_signature: rec.recorded_signature.clone(),
        git_commit: rec.git_commit.clone(),
    }
}

fn verify_record(
    repo_root: &Path,
    rec: MemoryRecord,
    score: Option<f64>,
    cache: &mut VerificationCache,
) -> VerifiedMemory {
    let snap = record_to_snapshot(&rec);
    let check = cache.check(repo_root, &snap);
    VerifiedMemory {
        id: rec.id,
        kind: rec.kind,
        title: rec.title,
        body: rec.body,
        tags: rec.tags,
        anchor: rec.anchor,
        stale: check.stale,
        stale_reason: check.stale_reason,
        current_signature: check.current_signature,
        score,
    }
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in tags {
        for piece in raw.split(',') {
            let t = piece.trim();
            if !t.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(t)) {
                out.push(t.to_string());
            }
        }
    }
    out
}

/// Convert arbitrary natural-language/symbol queries into safe FTS5 prefix OR expressions
/// so punctuation (`::`, `#`, `-`, `(`, `)`, `?`) never triggers SQLite FTS5 syntax errors.
fn build_safe_fts_query(raw: &str) -> String {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
        .into_iter()
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"*", t))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
