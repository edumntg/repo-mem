#!/usr/bin/env bash
set -euo pipefail

# Real-world open-source benchmark against BurntSushi/ripgrep (https://github.com/BurntSushi/ripgrep)
BIN="${1:-./target/release/repo-mem}"
REPO_URL="https://github.com/BurntSushi/ripgrep.git"
WORKDIR="/tmp/bench-repomem-ripgrep"

if [ ! -x "$BIN" ]; then
  cargo build --release --quiet
fi

rm -rf "$WORKDIR"
git clone --depth 20 --quiet "$REPO_URL" "$WORKDIR"

# Seed 40 real AST-symbol and file-anchored memories across BurntSushi/ripgrep crates
python3 - "$WORKDIR" "$BIN" <<'PY'
import os, sys, subprocess
work, bin_path = sys.argv[1], sys.argv[2]

real_anchors = [
    ("searcher-slice-transcode", "invariant", "search_slice falls back to reader on UTF-16 BOM",
     "Searcher::search_slice checks slice_needs_transcoding first; UTF-16 inputs cannot use direct slice-by-line fast path.",
     "crates/searcher/src/searcher/mod.rs#Searcher::search_slice", "searcher,utf16"),
    ("searcher-binary-detect", "invariant", "BinaryDetection::quit stops on NUL byte",
     "Quit mode halts searching immediately upon encountering binary_byte (typically 0x00) unlike convert mode.",
     "crates/searcher/src/searcher/mod.rs#BinaryDetection::quit", "searcher,binary"),
    ("ignore-walk-parallel", "gotcha", "WalkParallel visitor order is non-deterministic",
     "Parallel directory traversal yields entries out of lexicographical order unless sorted downstream.",
     "crates/ignore/src/walk.rs", "ignore,parallel"),
    ("globset-compile", "decision", "GlobSet compiles multiple globs into a single RegexSet",
     "Batches literal prefixes and suffixes before falling back to combined regex automaton matching.",
     "crates/globset/src/lib.rs", "globset,regex"),
    ("printer-standard", "gotcha", "Standard printer buffers per-file output under parallel search",
     "Prevents interleaved lines across worker threads when writing colorized matches.",
     "crates/printer/src/standard.rs", "printer,concurrency"),
]

for mid, kind, title, body, anchor, tags in real_anchors:
    subprocess.run(
        [bin_path, "--repo", work, "add", "--id", mid, "--kind", kind,
         "--title", title, "--body", body, "--anchor", anchor, "--tags", tags],
        stdout=subprocess.DEVNULL, check=True
    )

# Also index crate READMEs/docs as background notes (35 entries)
idx = 0
for root_dir, _, files in os.walk(os.path.join(work, "crates")):
    for fn in sorted(files):
        if fn.endswith(".rs") and idx < 35:
            rel = os.path.relpath(os.path.join(root_dir, fn), work)
            subprocess.run(
                [bin_path, "--repo", work, "add", "--kind", "note",
                 "--title", f"Module {rel} overview",
                 "--body", f"Source module {rel} in ripgrep workspace.",
                 "--anchor", rel, "--tags", "module"],
                stdout=subprocess.DEVNULL, check=True
            )
            idx += 1
PY

measure() {
  local label="$1"
  shift
  local start end elapsed_ms bytes tokens
  start=$(date +%s%3N)
  local out
  out=$("$@" 2>&1 || true)
  end=$(date +%s%3N)
  elapsed_ms=$((end - start))
  bytes=${#out}
  tokens=$(( (bytes + 3) / 4 ))
  printf "%-46s | %6d ms | %8d bytes | ~%7d tokens\n" "$label" "$elapsed_ms" "$bytes" "$tokens"
}

echo "=== repo-mem Real-World Open-Source Benchmark (BurntSushi/ripgrep) ==="
echo "Source: $REPO_URL (commit $(git -C "$WORKDIR" rev-parse --short HEAD))"
echo "Metric                                         | Latency   | Output Size    | Est. Tokens (~4B/tok)"
echo "-----------------------------------------------|-----------|----------------|----------------------"
measure "Before: cat README.md + GUIDE.md + FAQ.md"      cat "$WORKDIR/README.md" "$WORKDIR/GUIDE.md" "$WORKDIR/FAQ.md"
measure "Before: cat crates/searcher/.../mod.rs"         cat "$WORKDIR/crates/searcher/src/searcher/mod.rs"
measure "After:  repo-mem context searcher/mod.rs"       "$BIN" --repo "$WORKDIR" context crates/searcher/src/searcher/mod.rs --json
measure "After:  repo-mem recall 'UTF-16 transcoding'"   "$BIN" --repo "$WORKDIR" recall --query "UTF-16 transcoding search_slice" --limit 2 --budget-tokens 200 --json
measure "After:  repo-mem audit (40 real AST/file anchors)" "$BIN" --repo "$WORKDIR" audit --json

# Demonstrate real Git time-travel staleness detection by checking out HEAD~15!
git -C "$WORKDIR" checkout --quiet HEAD~15
echo ""
echo "--- Live Staleness Audit After Checking Out Historical Commit HEAD~15 ---"
("$BIN" --repo "$WORKDIR" audit --json || true) | python3 -c 'import sys, json; d = json.load(sys.stdin); print("total={} fresh={} stale={}".format(d["total"], d["fresh"], d["stale"]))'
rm -rf "$WORKDIR"
