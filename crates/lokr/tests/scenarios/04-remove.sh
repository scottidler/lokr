#!/usr/bin/env bash
# tier: fast
# 04 Remove: one file, then a dir, then a glob. Removed names leave `ls` and cannot be got;
# every other entry keeps its bytes.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
src="$HOME/project"
gen "$src/readme.txt" readme 900
gen "$src/secret.key" secret 64
gen "$src/drafts/one.md" draft-1 3000
gen "$src/drafts/two.md" draft-2 3100
gen "$src/logs/a.log" log-a 1000
gen "$src/logs/b.log" log-b 1100
gen "$src/logs/keep.txt" keep 120
mkdir -p "$W/expect"
cp -a "$src/." "$W/expect/"
want=$(ls_tree "$src")

start_daemon
lk_add "$HOME/box.7z" "$src/readme.txt" "$src/secret.key" "$src/drafts" "$src/logs" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/box.7z" "$want"

check_rest() {
    rm -rf out
    mkdir out
    lkn get -o out "$HOME/box.7z" "$@" >/dev/null
    same_tree "$W/expect" out
}

step "rm one file"
lkn rm "$HOME/box.7z" secret.key >/dev/null
rm "$W/expect/secret.key"
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect")"
fails "get of the removed file" lkn get -o "$W/miss" "$HOME/box.7z" secret.key
check_rest readme.txt drafts logs

step "rm a dir"
lkn rm "$HOME/box.7z" drafts >/dev/null
rm -r "$W/expect/drafts"
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect")"
fails "get of the removed dir" lkn get -o "$W/miss" "$HOME/box.7z" drafts
fails "get of a file in the removed dir" lkn get -o "$W/miss" "$HOME/box.7z" drafts/one.md
check_rest readme.txt logs

step "rm --glob 'logs/*.log'"
lkn rm --glob "$HOME/box.7z" 'logs/*.log' >/dev/null
rm "$W/expect/logs/a.log" "$W/expect/logs/b.log"
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect")"
fails "get of a globbed-away file" lkn get -o "$W/miss" "$HOME/box.7z" logs/a.log
check_rest readme.txt logs
gone "$W/miss" || [ -z "$(ls -A "$W/miss")" ] || fail "a refused get wrote into $W/miss"

no_plaintext
