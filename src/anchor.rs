use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use tree_sitter::{Language, Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust = 0,
    Python = 1,
    JavaScript = 2,
    TypeScript = 3,
    Tsx = 4,
    Go = 5,
}

thread_local! {
    static PARSER_POOL: RefCell<[Option<Parser>; 6]> = const {
        RefCell::new([None, None, None, None, None, None])
    };
}

impl Lang {
    #[inline]
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("rs") {
            Some(Self::Rust)
        } else if ext.eq_ignore_ascii_case("py") {
            Some(Self::Python)
        } else if ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("jsx")
            || ext.eq_ignore_ascii_case("mjs")
            || ext.eq_ignore_ascii_case("cjs")
        {
            Some(Self::JavaScript)
        } else if ext.eq_ignore_ascii_case("ts")
            || ext.eq_ignore_ascii_case("mts")
            || ext.eq_ignore_ascii_case("cts")
        {
            Some(Self::TypeScript)
        } else if ext.eq_ignore_ascii_case("tsx") {
            Some(Self::Tsx)
        } else if ext.eq_ignore_ascii_case("go") {
            Some(Self::Go)
        } else {
            None
        }
    }

    #[inline]
    fn ts_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
        }
    }

    #[inline]
    fn sep(self) -> &'static str {
        match self {
            Self::Rust => "::",
            _ => ".",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExtractedSym {
    pub id: String,
    pub name: String,
    pub signature: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnchorSnapshot {
    pub anchor_raw: String,
    pub anchor_kind: String, // "none" | "file" | "symbol" | "lines"
    pub file_path: String,
    pub symbol_id: String,
    pub start_line: usize,
    pub end_line: usize,
    pub sig_hash: String,
    pub content_hash: String,
    pub recorded_signature: String,
    pub git_commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StalenessCheck {
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_signature: Option<String>,
}

/// Fast deterministic 64-bit FNV-1a hash formatted as 16-char lowercase hex.
#[inline]
pub fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}

/// Normalize whitespace before hashing code bodies so trivial trailing newline differences don't false-trigger.
pub fn normalized_code_hash(code: &str) -> String {
    fnv1a_hex(code.trim().as_bytes())
}

pub fn current_git_head(repo: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn normalize_rel_path(repo: &Path, raw_file: &str) -> String {
    let p = Path::new(raw_file);
    if p.is_absolute() {
        if let Ok(stripped) = p.strip_prefix(repo) {
            return stripped.to_string_lossy().replace('\\', "/");
        }
    }
    raw_file
        .trim_start_matches("./")
        .replace('\\', "/")
}

/// Parse an anchor specification and capture its current cryptographic/structural snapshot:
/// - `None` or `""` -> repo-global memory
/// - `"src/billing.rs#charge_card"` -> AST symbol anchor (`sig_hash` + `content_hash`)
/// - `"src/billing.rs:L10-L25"` or `"src/billing.rs:10-25"` -> 1-indexed line-range anchor
/// - `"src/billing.rs"` -> whole-file anchor
pub fn capture_anchor(repo: &Path, anchor_spec: Option<&str>) -> Result<AnchorSnapshot> {
    let git_commit = current_git_head(repo);
    let Some(spec) = anchor_spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(AnchorSnapshot {
            anchor_raw: String::new(),
            anchor_kind: "none".to_string(),
            file_path: String::new(),
            symbol_id: String::new(),
            start_line: 0,
            end_line: 0,
            sig_hash: String::new(),
            content_hash: String::new(),
            recorded_signature: String::new(),
            git_commit,
        });
    };

    // 1. Symbol anchor: `file#SymbolId`
    if let Some((file_part, sym_part)) = spec.split_once('#') {
        let rel = normalize_rel_path(repo, file_part.trim());
        let sym_query = sym_part.trim();
        if sym_query.is_empty() {
            bail!("Empty symbol after '#' in anchor '{}'", spec);
        }
        let abs = repo.join(&rel);
        let src = fs::read_to_string(&abs)
            .with_context(|| format!("Anchor file '{}' does not exist", abs.display()))?;
        let lang = Lang::from_path(&abs).ok_or_else(|| {
            anyhow!(
                "Unsupported language for symbol anchor '{}'. Supported: .rs, .py, .js, .jsx, .ts, .tsx, .go",
                rel
            )
        })?;
        let syms = extract_symbols(lang, &src)?;
        let sym = resolve_sym(&syms, sym_query)?;
        let canonical_raw = format!("{}#{}", rel, sym.id);

        return Ok(AnchorSnapshot {
            anchor_raw: canonical_raw,
            anchor_kind: "symbol".to_string(),
            file_path: rel,
            symbol_id: sym.id.clone(),
            start_line: 0,
            end_line: 0,
            sig_hash: normalized_code_hash(&sym.signature),
            content_hash: normalized_code_hash(&sym.body),
            recorded_signature: sym.signature.clone(),
            git_commit,
        });
    }

    // 2. Line-range anchor: `file:L10-L25` or `file:10-25`
    if let Some((file_part, range_part)) = spec.rsplit_once(':') {
        if let Some((start_l, end_l)) = parse_line_range_spec(range_part) {
            let rel = normalize_rel_path(repo, file_part.trim());
            let abs = repo.join(&rel);
            let src = fs::read_to_string(&abs)
                .with_context(|| format!("Anchor file '{}' does not exist", abs.display()))?;
            let slice = slice_lines(&src, start_l, end_l)?;
            let canonical_raw = format!("{}:L{}-L{}", rel, start_l, end_l);
            return Ok(AnchorSnapshot {
                anchor_raw: canonical_raw,
                anchor_kind: "lines".to_string(),
                file_path: rel,
                symbol_id: String::new(),
                start_line: start_l,
                end_line: end_l,
                sig_hash: String::new(),
                content_hash: normalized_code_hash(&slice),
                recorded_signature: String::new(),
                git_commit,
            });
        }
    }

    // 3. Whole-file anchor: `file`
    let rel = normalize_rel_path(repo, spec);
    let abs = repo.join(&rel);
    let src = fs::read_to_string(&abs)
        .with_context(|| format!("Anchor file '{}' does not exist", abs.display()))?;
    Ok(AnchorSnapshot {
        anchor_raw: rel.clone(),
        anchor_kind: "file".to_string(),
        file_path: rel,
        symbol_id: String::new(),
        start_line: 0,
        end_line: 0,
        sig_hash: String::new(),
        content_hash: normalized_code_hash(&src),
        recorded_signature: String::new(),
        git_commit,
    })
}

fn parse_line_range_spec(s: &str) -> Option<(usize, usize)> {
    let t = s.trim();
    let (a, b) = t.split_once('-').or_else(|| t.split_once(':'))?;
    let start: usize = a.trim().trim_start_matches(['L', 'l']).parse().ok()?;
    let end: usize = b.trim().trim_start_matches(['L', 'l']).parse().ok()?;
    if start == 0 || end < start {
        return None;
    }
    Some((start, end))
}

fn slice_lines(src: &str, start_line: usize, end_line: usize) -> Result<String> {
    let lines: Vec<&str> = src.lines().collect();
    if start_line == 0 || end_line < start_line || end_line > lines.len() {
        bail!(
            "Line range L{}-L{} out of bounds (file has {} lines)",
            start_line,
            end_line,
            lines.len()
        );
    }
    Ok(lines[start_line - 1..end_line].join("\n"))
}

/// Per-query file & AST cache so auditing or recalling dozens of memories parses each file at most once.
#[derive(Default)]
pub struct VerificationCache {
    files: HashMap<String, Option<String>>,
    symbols: HashMap<String, Vec<ExtractedSym>>,
}

impl VerificationCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_file<'a>(&'a mut self, repo: &Path, rel: &str) -> Option<&'a str> {
        if !self.files.contains_key(rel) {
            let content = fs::read_to_string(repo.join(rel)).ok();
            self.files.insert(rel.to_string(), content);
        }
        self.files.get(rel).and_then(|o| o.as_deref())
    }

    fn get_symbols<'a>(&'a mut self, repo: &Path, rel: &str) -> Option<&'a [ExtractedSym]> {
        if !self.symbols.contains_key(rel) {
            let src = self.get_file(repo, rel)?.to_string();
            let lang = Lang::from_path(Path::new(rel))?;
            let parsed = extract_symbols(lang, &src).ok()?;
            self.symbols.insert(rel.to_string(), parsed);
        }
        self.symbols.get(rel).map(|v| v.as_slice())
    }

    pub fn check(&mut self, repo: &Path, snap: &AnchorSnapshot) -> StalenessCheck {
        match snap.anchor_kind.as_str() {
            "none" | "" => StalenessCheck {
                stale: false,
                stale_reason: None,
                current_signature: None,
            },
            "file" => {
                let Some(src) = self.get_file(repo, &snap.file_path) else {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("file_deleted".to_string()),
                        current_signature: None,
                    };
                };
                if normalized_code_hash(src) != snap.content_hash {
                    StalenessCheck {
                        stale: true,
                        stale_reason: Some("file_modified".to_string()),
                        current_signature: None,
                    }
                } else {
                    StalenessCheck {
                        stale: false,
                        stale_reason: None,
                        current_signature: None,
                    }
                }
            }
            "lines" => {
                let Some(src) = self.get_file(repo, &snap.file_path) else {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("file_deleted".to_string()),
                        current_signature: None,
                    };
                };
                let Ok(slice) = slice_lines(src, snap.start_line, snap.end_line) else {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("lines_out_of_bounds".to_string()),
                        current_signature: None,
                    };
                };
                if normalized_code_hash(&slice) != snap.content_hash {
                    StalenessCheck {
                        stale: true,
                        stale_reason: Some("lines_changed".to_string()),
                        current_signature: None,
                    }
                } else {
                    StalenessCheck {
                        stale: false,
                        stale_reason: None,
                        current_signature: None,
                    }
                }
            }
            "symbol" => {
                if self.get_file(repo, &snap.file_path).is_none() {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("file_deleted".to_string()),
                        current_signature: None,
                    };
                }
                let Some(syms) = self.get_symbols(repo, &snap.file_path) else {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("parse_failed".to_string()),
                        current_signature: None,
                    };
                };
                let Ok(sym) = resolve_sym(syms, &snap.symbol_id) else {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("symbol_deleted".to_string()),
                        current_signature: None,
                    };
                };
                let cur_sig_hash = normalized_code_hash(&sym.signature);
                if cur_sig_hash != snap.sig_hash {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("symbol_signature_changed".to_string()),
                        current_signature: Some(sym.signature.clone()),
                    };
                }
                let cur_body_hash = normalized_code_hash(&sym.body);
                if cur_body_hash != snap.content_hash {
                    return StalenessCheck {
                        stale: true,
                        stale_reason: Some("symbol_body_changed".to_string()),
                        current_signature: Some(sym.signature.clone()),
                    };
                }
                StalenessCheck {
                    stale: false,
                    stale_reason: None,
                    current_signature: None,
                }
            }
            _ => StalenessCheck {
                stale: false,
                stale_reason: None,
                current_signature: None,
            },
        }
    }
}

pub fn extract_symbols(lang: Lang, source: &str) -> Result<Vec<ExtractedSym>> {
    let tree = PARSER_POOL.with(|cell| -> Result<tree_sitter::Tree> {
        let mut pool = cell.borrow_mut();
        let idx = lang as usize;
        if pool[idx].is_none() {
            let mut p = Parser::new();
            p.set_language(&lang.ts_language())
                .map_err(|e| anyhow!("tree-sitter init error: {}", e))?;
            pool[idx] = Some(p);
        }
        pool[idx]
            .as_mut()
            .unwrap()
            .parse(source, None)
            .ok_or_else(|| anyhow!("tree-sitter parse returned None"))
    })?;
    let mut out = Vec::with_capacity(16);
    walk_ast(lang, tree.root_node(), source, None, &mut out);
    Ok(out)
}

fn resolve_sym<'a>(syms: &'a [ExtractedSym], query: &str) -> Result<&'a ExtractedSym> {
    let norm = query.replace("::", ".");
    if let Some(hit) = syms
        .iter()
        .find(|s| s.id == query || s.id.replace("::", ".") == norm)
    {
        return Ok(hit);
    }
    let by_name: Vec<&ExtractedSym> = syms.iter().filter(|s| s.name == query).collect();
    if by_name.len() == 1 {
        return Ok(by_name[0]);
    }
    if by_name.len() > 1 {
        let ids: Vec<&str> = by_name.iter().map(|s| s.id.as_str()).collect();
        bail!("Ambiguous symbol '{}'. Matches: {}", query, ids.join(", "));
    }
    let avail: Vec<&str> = syms.iter().take(12).map(|s| s.id.as_str()).collect();
    bail!("Symbol '{}' not found. Available: [{}]", query, avail.join(", "));
}

#[inline]
fn text_slice<'a>(n: Node, src: &'a str) -> &'a str {
    &src[n.start_byte()..n.end_byte()]
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

fn sig_of(n: Node, src: &str, body_field: Option<&str>) -> String {
    let raw = body_field
        .and_then(|f| n.child_by_field_name(f))
        .map(|b| &src[n.start_byte()..b.start_byte()])
        .unwrap_or_else(|| text_slice(n, src).lines().next().unwrap_or(""));
    let mut out = collapse_ws(raw);
    while out.ends_with('{') || out.ends_with(':') || out.ends_with(' ') {
        out.pop();
    }
    out
}

fn qualify(lang: Lang, parent: Option<&str>, name: &str) -> String {
    match parent {
        Some(p) => format!("{}{}{}", p, lang.sep(), name),
        None => name.to_string(),
    }
}

fn record(
    lang: Lang,
    n: Node,
    src: &str,
    parent: Option<&str>,
    name: String,
    body_field: Option<&str>,
    out: &mut Vec<ExtractedSym>,
) -> String {
    let id = qualify(lang, parent, &name);
    out.push(ExtractedSym {
        id: id.clone(),
        name,
        signature: sig_of(n, src, body_field),
        body: text_slice(n, src).to_string(),
    });
    id
}

fn walk_ast(lang: Lang, node: Node, src: &str, parent: Option<&str>, out: &mut Vec<ExtractedSym>) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match lang {
            Lang::Rust => match child.kind() {
                "function_item"
                | "struct_item"
                | "enum_item"
                | "type_item"
                | "const_item"
                | "static_item" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        record(lang, child, src, parent, text_slice(n, src).into(), Some("body"), out);
                    }
                }
                "trait_item" | "mod_item" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        let id = record(lang, child, src, parent, text_slice(n, src).into(), Some("body"), out);
                        if let Some(b) = child.child_by_field_name("body") {
                            walk_ast(lang, b, src, Some(&id), out);
                        }
                    }
                }
                "impl_item" => {
                    let ty = child
                        .child_by_field_name("type")
                        .map(|n| collapse_ws(text_slice(n, src)))
                        .unwrap_or_else(|| "impl".into());
                    let p = qualify(lang, parent, &ty);
                    if let Some(b) = child.child_by_field_name("body") {
                        walk_ast(lang, b, src, Some(&p), out);
                    }
                }
                _ => {}
            },
            Lang::Python => match child.kind() {
                "decorated_definition" => {
                    if let Some(def) = child.child_by_field_name("definition") {
                        walk_py_single(def, Some(child), src, parent, out);
                    }
                }
                _ => walk_py_single(child, None, src, parent, out),
            },
            Lang::JavaScript | Lang::TypeScript | Lang::Tsx => {
                walk_jsts_single(lang, child, src, parent, out);
            }
            Lang::Go => match child.kind() {
                "function_declaration" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        record(lang, child, src, parent, text_slice(n, src).into(), Some("body"), out);
                    }
                }
                "method_declaration" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        let recv = child.child_by_field_name("receiver").map(|r| {
                            text_slice(r, src)
                                .trim_matches(|c| c == '(' || c == ')' || c == ' ')
                                .split_whitespace()
                                .last()
                                .unwrap_or("")
                                .trim_start_matches('*')
                                .to_string()
                        });
                        record(
                            lang,
                            child,
                            src,
                            recv.as_deref().filter(|s| !s.is_empty()).or(parent),
                            text_slice(n, src).into(),
                            Some("body"),
                            out,
                        );
                    }
                }
                "type_declaration" => {
                    let mut c2 = child.walk();
                    for spec in child.children(&mut c2) {
                        if spec.kind() == "type_spec" {
                            if let Some(n) = spec.child_by_field_name("name") {
                                record(lang, child, src, parent, text_slice(n, src).into(), None, out);
                            }
                        }
                    }
                }
                _ => {}
            },
        }
    }
}

fn walk_py_single(
    node: Node,
    outer_span: Option<Node>,
    src: &str,
    parent: Option<&str>,
    out: &mut Vec<ExtractedSym>,
) {
    let span_node = outer_span.unwrap_or(node);
    match node.kind() {
        "function_definition" => {
            if let Some(n) = node.child_by_field_name("name") {
                let id = qualify(Lang::Python, parent, text_slice(n, src));
                out.push(ExtractedSym {
                    id,
                    name: text_slice(n, src).into(),
                    signature: sig_of(node, src, Some("body")),
                    body: text_slice(span_node, src).into(),
                });
            }
        }
        "class_definition" => {
            if let Some(n) = node.child_by_field_name("name") {
                let id = qualify(Lang::Python, parent, text_slice(n, src));
                out.push(ExtractedSym {
                    id: id.clone(),
                    name: text_slice(n, src).into(),
                    signature: sig_of(node, src, Some("body")),
                    body: text_slice(span_node, src).into(),
                });
                if let Some(b) = node.child_by_field_name("body") {
                    walk_ast(Lang::Python, b, src, Some(&id), out);
                }
            }
        }
        _ => {}
    }
}

fn walk_jsts_single(
    lang: Lang,
    node: Node,
    src: &str,
    parent: Option<&str>,
    out: &mut Vec<ExtractedSym>,
) {
    match node.kind() {
        "export_statement" => {
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                walk_jsts_single(lang, ch, src, parent, out);
            }
        }
        "function_declaration" | "method_definition" | "interface_declaration" | "type_alias_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                record(lang, node, src, parent, text_slice(n, src).into(), Some("body"), out);
            }
        }
        "class_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                let id = record(lang, node, src, parent, text_slice(n, src).into(), Some("body"), out);
                if let Some(b) = node.child_by_field_name("body") {
                    walk_ast(lang, b, src, Some(&id), out);
                }
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                if ch.kind() == "variable_declarator" {
                    if let (Some(n), Some(v)) =
                        (ch.child_by_field_name("name"), ch.child_by_field_name("value"))
                    {
                        if v.kind() == "arrow_function" || v.kind() == "function_expression" {
                            record(lang, node, src, parent, text_slice(n, src).into(), None, out);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}
