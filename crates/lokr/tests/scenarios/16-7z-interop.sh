#!/usr/bin/env bash
# tier: slow
# 16 7z interop: the system 7z extracts a lokr archive, after an add, a mv and an rm, to files
# whose hashes equal the originals. The password goes on 7z's stdin, never in argv.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
command -v 7z >/dev/null || fail "16: the system 7z is missing"

step "fixtures"
gen "$HOME/vault/statement.pdf" statement 40000
gen "$HOME/vault/photos/IMG_0001.jpg" img-1 70000
gen "$HOME/vault/photos/IMG_0002.jpg" img-2 71000
gen "$HOME/vault/notes/plan.md" plan 3000
gen "$HOME/vault/notes/scratch.md" scratch 1000
mkdir -p "$HOME/vault/empty" "$W/expect"
: >"$HOME/vault/notes/empty.txt"
cp -a "$HOME/vault" "$W/expect/"

start_daemon
lk_add "$HOME/vault.7z" "$HOME/vault" <<<"$(pw "$P" "$P")" >/dev/null
lkn mv "$HOME/vault.7z" vault/statement.pdf vault/statement-2025.pdf >/dev/null
mv "$W/expect/vault/statement.pdf" "$W/expect/vault/statement-2025.pdf"
lkn rm "$HOME/vault.7z" vault/notes/scratch.md >/dev/null
rm "$W/expect/vault/notes/scratch.md"
assert_ls "$HOME/vault.7z" "$(ls_tree "$W/expect/vault" vault)"

step "7z x with the password on stdin"
mkdir x
if ! timeout 120 7z x -ox "$HOME/vault.7z" <<<"$P" >"$W/7z.out" 2>&1; then
    cat "$W/7z.out" >&2
    fail "16: 7z x failed"
fi
same_tree "$W/expect/vault" x/vault

no_plaintext
