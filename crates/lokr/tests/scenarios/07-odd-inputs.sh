#!/usr/bin/env bash
# tier: fast
# 07 Odd inputs: an empty file, an empty dir, names with spaces and unicode, and a leading-dash
# name added as ./-x.txt all round-trip. An empty dir made in a checkout is not written back
# (won't fix: it carries no data).
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
odd="$HOME/odd"
mkdir -p "$odd/empty dir" "$odd/über ordner"
: >"$odd/empty.txt"
gen "$odd/name with spaces.txt" spaces 1234
gen "$odd/über ordner/résumé – final.pdf" unicode 4321
gen "$odd/日本語.txt" cjk 777
gen "$W/fx/-x.txt" dash 99
cp "$W/fx/-x.txt" "$HOME/-x.txt"
dash_sha=$(sha "$W/fx/-x.txt")
snap odd "$odd"
want=$(ls_tree "$odd" odd)

start_daemon
step "add the tree, and a leading-dash file as ./-x.txt"
lk_add "$HOME/odd.7z" "$odd" <<<"$(pw "$P" "$P")" >/dev/null
gone "$odd" || fail "the source tree is still on disk"
assert_ls "$HOME/odd.7z" "$want"
cd "$HOME"
lk_add "$HOME/odd.7z" ./-x.txt </dev/null >/dev/null
cd "$W"
gone "$HOME/-x.txt" || fail "-x.txt is still on disk"
assert_ls "$HOME/odd.7z" "$want
-x.txt file 99"

step "get everything back"
mkdir out
lkn get -o out "$HOME/odd.7z" odd >/dev/null
same_tree snap:odd out/odd
lkn get -o out "$HOME/odd.7z" ./-x.txt >/dev/null
eq "-x.txt bytes" "$dash_sha" "$(sha out/-x.txt)"

step "an empty dir made in a checkout is not written back"
dir=$(lkn checkout "$HOME/odd.7z" 2>/dev/null)
mkdir "$dir/odd/new empty"
lkn checkin "$HOME/odd.7z" >/dev/null
assert_ls "$HOME/odd.7z" "$want
-x.txt file 99"

no_plaintext
