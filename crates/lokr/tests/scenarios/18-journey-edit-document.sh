#!/usr/bin/env bash
# tier: fast
# 18 Journey: edit a document. Check it out, edit it, check it out again (same dir, the edit is
# still there), check it in by the archive's name, and get the edited copy back out.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
printf 'draft one\n' >report.txt
start_daemon
ok "add" lk_add box.7z report.txt <<<"$(pw "$P" "$P")"

step "checkout, edit, checkout again"
ok "checkout" lk checkout box.7z </dev/null
first=${OUT%$'\n'}
printf 'draft two, edited\n' >"$first/report.txt"
ok "second checkout" lk checkout box.7z </dev/null
eq "a second checkout reuses the live one" "$first" "${OUT%$'\n'}"
eq "the edit is still in the checkout" "draft two, edited" "$(cat "$first/report.txt")"

step "checkin by the archive's name"
ok "checkin" lk checkin box.7z </dev/null
has "checkin counts what it wrote" ": 1 file written back" "$OUT"
gone "$first" || fail "checkin left the checkout dir $first"

step "get the edited copy"
mkdir out
ok "get" lk get -o "$PWD/out" box.7z report.txt </dev/null
eq "get returns the edit" "draft two, edited" "$(cat out/report.txt)"

no_plaintext
