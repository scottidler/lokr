#!/usr/bin/env bash
# tier: fast
# 10 Duplicate and changed adds: the same file again is unchanged and its source still goes;
# different bytes under the same name keep both; --replace makes the new bytes win.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$W/fx/v1/notes.txt" notes-v1 2000
gen "$W/fx/v2/notes.txt" notes-v2 2100
gen "$W/fx/v3/notes.txt" notes-v3 2200
v1=$(sha "$W/fx/v1/notes.txt")
v2=$(sha "$W/fx/v2/notes.txt")
v3=$(sha "$W/fx/v3/notes.txt")
kept="notes.lokr-${v2:0:8}.txt"

start_daemon
step "first add"
mkdir -p "$HOME/a" "$HOME/b" "$HOME/c"
cp "$W/fx/v1/notes.txt" "$HOME/a/notes.txt"
lk_add "$HOME/box.7z" "$HOME/a/notes.txt" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/box.7z" "notes.txt file 2000"
box_sha=$(sha "$HOME/box.7z")

step "the same bytes again: unchanged, and the source is removed"
cp "$W/fx/v1/notes.txt" "$HOME/a/notes.txt"
lk_add "$HOME/box.7z" "$HOME/a/notes.txt" </dev/null >/dev/null
gone "$HOME/a/notes.txt" || fail "the unchanged source is still on disk"
assert_ls "$HOME/box.7z" "notes.txt file 2000"
eq "an unchanged add leaves the archive as it was" "$box_sha" "$(sha "$HOME/box.7z")"

step "different bytes under the same name, from another dir: both kept"
cp "$W/fx/v2/notes.txt" "$HOME/b/notes.txt"
lk_add "$HOME/box.7z" "$HOME/b/notes.txt" </dev/null >/dev/null
assert_ls "$HOME/box.7z" "notes.txt file 2000
$kept file 2100"
mkdir out
lkn get -o out "$HOME/box.7z" notes.txt "$kept" >/dev/null
eq "notes.txt keeps v1" "$v1" "$(sha out/notes.txt)"
eq "$kept holds v2" "$v2" "$(sha "out/$kept")"

step "--replace: the new bytes win"
cp "$W/fx/v3/notes.txt" "$HOME/c/notes.txt"
lk_add --replace "$HOME/box.7z" "$HOME/c/notes.txt" </dev/null >/dev/null
assert_ls "$HOME/box.7z" "notes.txt file 2200
$kept file 2100"
mkdir out2
lkn get -o out2 "$HOME/box.7z" notes.txt "$kept" >/dev/null
eq "notes.txt now holds v3" "$v3" "$(sha out2/notes.txt)"
eq "$kept still holds v2" "$v2" "$(sha "out2/$kept")"

no_plaintext
