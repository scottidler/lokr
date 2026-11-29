#!/usr/bin/env bash
# The doc runner: runs every fenced `bash example` block in README.md and in each
# plugin/skills/*/SKILL.md against a sandbox daemon, so a stale example fails `otto scenarios`.
# A block is self-contained and runs under `bash -e` in a fresh directory holding the fixture
# files; a plain ```bash block is syntax, not an example, and is never run. Every password
# prompt is answered with the fixture password, through a `lokr` function that shadows the binary
# (a block that already says `lokr --password-stdin ...` supplies its own stdin).
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

REPO=$(cd "$SC_DIR/../../../.." && pwd)
DOCS=("$REPO/README.md")
SKILLS=(add checkout get ls lock merge mv passwd rm status)
for skill in "${SKILLS[@]}"; do
    [ -f "$REPO/plugin/skills/$skill/SKILL.md" ] || fail "no skill $skill in plugin/skills"
    DOCS+=("$REPO/plugin/skills/$skill/SKILL.md")
done

# `extract DOC OUTDIR`: one file per example block, named by the block's first line number.
extract() {
    awk -v out="$2" '
        /^```bash example$/ { inside = 1; file = sprintf("%s/%05d.sh", out, NR); next }
        /^```$/ && inside   { inside = 0; close(file); next }
        inside              { print > file }
    ' "$1"
}

fixtures() {
    mkdir -p "$1/docs" "$1/trip/sub"
    echo "notes" >"$1/notes.txt"
    echo "todo" >"$1/todo.txt"
    echo "report" >"$1/report.pdf"
    echo "a" >"$1/docs/a.txt"
    echo "one" >"$1/trip/IMG_0001.jpg"
    echo "two" >"$1/trip/IMG_0002.jpg"
    echo "x" >"$1/trip/sub/x.jpg"
}

step "start"
start_daemon
export PW="$P"
printf '%s\n' "$P" "$P" "$P" "$P" >"$W/pwlines"
cat >"$W/preamble.sh" <<PREAMBLE
set -euo pipefail
lokr() {
    if [ "\${1:-}" = "--password-stdin" ]; then
        timeout 30 "$LOKR_BIN_DIR/lokr" "\$@"
    else
        timeout 30 "$LOKR_BIN_DIR/lokr" --password-stdin "\$@" <"$W/pwlines"
    fi
}
PREAMBLE

total=0
for doc in "${DOCS[@]}"; do
    name=${doc#"$REPO"/}
    blocks="$W/blocks/$(echo "$name" | tr / -)"
    mkdir -p "$blocks"
    extract "$doc" "$blocks"
    count=0
    for block in "$blocks"/*.sh; do
        [ -e "$block" ] || break
        line=$((10#$(basename "$block" .sh)))
        total=$((total + 1))
        count=$((count + 1))
        dir="$W/ex/$total"
        fixtures "$dir"
        rc=0
        (cd "$dir" && bash -c 'source "$1"; source "$2"' _ "$W/preamble.sh" "$block") >"$W/block.out" 2>&1 || rc=$?
        if [ "$rc" -ne 0 ]; then
            echo "--- the example block after $name:$line" >&2
            cat "$block" >&2
            echo "--- its output" >&2
            cat "$W/block.out" >&2
            fail "docs: $name:$line exited $rc"
        fi
    done
    [ "$count" -gt 0 ] || fail "docs: $name holds no 'bash example' block"
    step "$name: $count example blocks ran"
done

no_plaintext
step "$total example blocks ran"
