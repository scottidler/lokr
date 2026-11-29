#!/usr/bin/env bash
# tier: fast
# 14 Reorganize: `mv` moves a dir into another and renames a file; every entry keeps its bytes
# under its new name, and the old names are gone.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/files/a.pdf" a 2500
gen "$HOME/files/scans/x.pdf" scan-x 6000
gen "$HOME/files/scans/y.pdf" scan-y 6100
gen "$HOME/files/documents/letter.pdf" letter 3000
mkdir -p "$W/expect"
cp -a "$HOME/files/." "$W/expect/"

start_daemon
lk_add "$HOME/vault.7z" "$HOME/files/a.pdf" "$HOME/files/scans" "$HOME/files/documents" \
    <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/vault.7z" "$(ls_tree "$W/expect")"

check_vault() {
    assert_ls "$HOME/vault.7z" "$(ls_tree "$W/expect")"
    rm -rf out
    mkdir out
    lkn get -o out "$HOME/vault.7z" "$@" >/dev/null
    same_tree "$W/expect" out
}

step "mv scans/ documents/"
lkn mv "$HOME/vault.7z" scans/ documents/ >/dev/null
mv "$W/expect/scans" "$W/expect/documents/scans"
check_vault a.pdf documents
fails "get of the old name scans/x.pdf" lkn get -o "$W/miss" "$HOME/vault.7z" scans/x.pdf

step "mv a.pdf b.pdf"
lkn mv "$HOME/vault.7z" a.pdf b.pdf >/dev/null
mv "$W/expect/a.pdf" "$W/expect/b.pdf"
check_vault b.pdf documents
fails "get of the old name a.pdf" lkn get -o "$W/miss" "$HOME/vault.7z" a.pdf

no_plaintext
