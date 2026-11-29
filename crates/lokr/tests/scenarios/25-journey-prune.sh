#!/usr/bin/env bash
# tier: fast
# 25 Journey: clean up a folder through a checkout. Delete the old logs in it and check in: the
# archive keeps them and says how to remove them. Check out again, delete them, and `checkin
# --prune` removes them while the edit lands in the same write.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work/logs"
cd "$HOME/work"

step "fixtures"
printf 'keep me\n' >notes.txt
printf 'stale one\n' >logs/old-1.log
printf 'stale two\n' >logs/old-2.log
all=$(printf '%s\n' logs logs/old-1.log logs/old-2.log notes.txt)
start_daemon
ok "add" lk_add box.7z notes.txt logs <<<"$(pw "$P" "$P")"
eq "ls after the add" "$all" "$(names box.7z)"

step "delete the logs in a checkout; a plain checkin keeps them"
ok "checkout" lk checkout box.7z </dev/null
dir=${OUT%$'\n'}
rm -r "$dir/logs"
ok "plain checkin" lk checkin box.7z </dev/null
ends "checkin names what it kept and how to remove it" \
    $'1 deleted in the checkout are still in the archive:\n  logs\nlokr rm ~/work/box.7z logs\n' "$OUT"
eq "a plain checkin never shrinks the archive" "$all" "$(names box.7z)"

step "delete them again and edit; checkin --prune removes them in the same write"
ok "checkout again" lk checkout box.7z </dev/null
dir=${OUT%$'\n'}
rm -r "$dir/logs"
printf 'keep me, edited\n' >"$dir/notes.txt"
ok "checkin --prune" lk checkin --prune box.7z </dev/null
ends "checkin --prune's lines" $': 1 file written back\n~/work/box.7z: pruned 3\n  logs\n' "$OUT"
eq "ls after the prune" notes.txt "$(names box.7z)"
mkdir out
ok "get" lk get -o "$PWD/out" box.7z notes.txt </dev/null
eq "the edit landed" "keep me, edited" "$(cat out/notes.txt)"

no_plaintext
