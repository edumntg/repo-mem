#!/usr/bin/env bash
set -euo pipefail

BIN="${1:-./target/release/repo-mem}"
if [ ! -x "$BIN" ]; then
  cargo build --release --quiet
fi

WORKDIR=$(mktemp -d /tmp/repo-mem-bench-XXXXXX)
trap 'rm -rf "$WORKDIR"' EXIT

mkdir -p "$WORKDIR/src" "$WORKDIR/docs"
cat > "$WORKDIR/src/billing.rs" <<'RS'
pub struct Billing;
impl Billing {
    pub fn charge_card(amount_cents: i64) -> bool { amount_cents > 0 }
    pub fn sync_ledger() {}
}
RS

# Generate a realistic bloated static AGENTS.md / docs knowledge dump (180 notes, ~48 KB)
python3 - "$WORKDIR" "$BIN" <<'PY'
import os, sys, subprocess
work, bin_path = sys.argv[1], sys.argv[2]

static_notes = []
for i in range(180):
    title = f"Subsystem module-{i} operational invariant and historical debugging notes"
    body = (
        f"When working on module_{i}, ensure cacheshard_{i} is initialized before running "
        f"migrations. Historical postmortem #{1000+i}: avoid polling intervals below 250ms "
        f"because connection pool saturation occurs under burst traffic."
    )
    static_notes.append(f"## {title}\n\n{body}\n")
    subprocess.run(
        [bin_path, "--repo", work, "add", "--kind", "note", "--title", title, "--body", body, "--tags", f"mod{i},ops"],
        stdout=subprocess.DEVNULL, check=True
    )

# Add 2 target memories anchored to src/billing.rs#Billing::charge_card
subprocess.run(
    [bin_path, "--repo", work, "add", "--id", "billing-cents", "--kind", "invariant",
     "--title", "charge_card requires i64 integer cents",
     "--body", "Never pass f64 dollars; Stripe upstream expects integer minor units (cents) and currency ISO code.",
     "--tags", "billing,stripe", "--anchor", "src/billing.rs#Billing::charge_card"],
    stdout=subprocess.DEVNULL, check=True
)
static_notes.append("## charge_card requires i64 integer cents\n\nNever pass f64 dollars; Stripe upstream expects integer minor units.\n")

with open(os.path.join(work, "AGENTS_KNOWLEDGE.md"), "w") as f:
    f.write("\n".join(static_notes))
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
  printf "%-44s | %6d ms | %8d bytes | ~%7d tokens\n" "$label" "$elapsed_ms" "$bytes" "$tokens"
}

echo "=== repo-mem Before/After Benchmark (181 Repo Memories) ==="
echo "Metric                                       | Latency   | Output Size    | Est. Tokens (~4B/tok)"
echo "---------------------------------------------|-----------|----------------|----------------------"
measure "Before: cat static AGENTS_KNOWLEDGE.md"       cat "$WORKDIR/AGENTS_KNOWLEDGE.md"
measure "After:  repo-mem context src/billing.rs"      "$BIN" --repo "$WORKDIR" context src/billing.rs --json
measure "After:  repo-mem recall 'Stripe cents'"       "$BIN" --repo "$WORKDIR" recall --query "Stripe cents charge_card" --limit 3 --budget-tokens 200 --json
measure "After:  repo-mem audit (181 memories)"        "$BIN" --repo "$WORKDIR" audit --json
