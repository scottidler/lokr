#!/usr/bin/env bash
# tier: fast
# 03 List: add, watch, merge, checkout and rm in one run, with the listing checked after each.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/notes/todo.txt" todo 700
gen "$HOME/notes/ideas.md" ideas 2100
mkdir -p "$HOME/notes/archive"
gen "$W/fx/scan.txt" scan 5100
gen "$W/fx/ideas-v2.md" ideas-v2 2300
gen "$W/fx/journal.md" journal 1500
mkdir -p "$W/expect"
cp -a "$HOME/notes" "$W/expect/"
mkdir -p "$HOME/inbox"
cat >"$XDG_CONFIG_HOME/lokr/lokr.yml" <<YAML
watch:
  - path: ~/inbox
    patterns: ["*.txt"]
    archive: inbox.7z
    debounce: 1s
YAML

step "add"
start_daemon
lk_add "$HOME/box.7z" "$HOME/notes" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/notes" notes)"

step "watch"
lk --password-stdin unlock "$HOME/inbox/inbox.7z" <<<"$(pw "$P" "$P")" >/dev/null
cp "$W/fx/scan.txt" "$HOME/inbox/scan.txt"
sources "$HOME/inbox/scan.txt"
wait_for "the watcher archived scan.txt" 30 gone "$HOME/inbox/scan.txt"
assert_ls "$HOME/inbox/inbox.7z" "scan.txt file 5100"

step "merge"
lkn merge "$HOME/inbox/inbox.7z" "$HOME/box.7z" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/notes" notes)
scan.txt file 5100"
gone "$HOME/inbox/inbox.7z" || fail "merge left the inbox $HOME/inbox/inbox.7z"

step "checkout: edit one, add one"
dir=$(lkn checkout "$HOME/box.7z" 2>/dev/null)
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/notes" notes)
scan.txt file 5100"
cp "$W/fx/ideas-v2.md" "$dir/notes/ideas.md"
cp "$W/fx/journal.md" "$dir/notes/journal.md"
cp "$W/fx/ideas-v2.md" "$W/expect/notes/ideas.md"
cp "$W/fx/journal.md" "$W/expect/notes/journal.md"
lkn checkin "$HOME/box.7z" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/notes" notes)
scan.txt file 5100"

step "rm"
lkn rm "$HOME/box.7z" notes/todo.txt >/dev/null
rm "$W/expect/notes/todo.txt"
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/notes" notes)
scan.txt file 5100"

mkdir out
lkn get -o out "$HOME/box.7z" notes >/dev/null
same_tree "$W/expect/notes" out/notes
no_plaintext
