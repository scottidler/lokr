#!/usr/bin/env bash
# tier: fast
# 01 Download, watch, merge: a watched folder archives five PDFs, then one `merge` with no
# password moves them into a vault that shares the password, and again from a cold cache with
# one stdin line.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
for n in 1 2 3 4 5; do
    gen "$W/fx/statement-$n.pdf" "statement-$n" $((20000 + n * 1111))
done
gen "$W/fx/contract.pdf" contract 31337
snap all "$W/fx"
mkdir -p "$HOME/dl" "$HOME/seed"
cp "$W/fx/contract.pdf" "$HOME/seed/contract.pdf"
cat >"$XDG_CONFIG_HOME/lokr/lokr.yml" <<YAML
watch:
  - path: ~/dl
    patterns: ["*.pdf"]
    archive: archive.7z
    debounce: 1s
YAML

step "seed vault.7z"
start_daemon
lk_add "$HOME/vault.7z" "$HOME/seed/contract.pdf" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/vault.7z" "contract.pdf file 31337"

step "restart, unlock the new watch archive"
restart_daemon
lk --password-stdin unlock "$HOME/dl/archive.7z" <<<"$(pw "$P" "$P")" >/dev/null

step "five downloads land as .part, then are renamed"
for n in 1 2 3 4 5; do
    cp "$W/fx/statement-$n.pdf" "$HOME/dl/statement-$n.pdf.part"
    mv "$HOME/dl/statement-$n.pdf.part" "$HOME/dl/statement-$n.pdf"
    sources "$HOME/dl/statement-$n.pdf"
done

only_the_archive() {
    [ "$(ls -A "$HOME/dl")" = archive.7z ]
}
wait_for "the watcher archived every download" 30 only_the_archive
statements=""
for n in 1 2 3 4 5; do
    statements+="statement-$n.pdf file $((20000 + n * 1111))"$'\n'
done
assert_ls "$HOME/dl/archive.7z" "$statements"

step "merge with no password: the vault shares the watch archive's"
lkn merge "$HOME/dl/archive.7z" "$HOME/vault.7z" >/dev/null
assert_ls "$HOME/vault.7z" "${statements}contract.pdf file 31337"

step "get all six back"
mkdir out
lkn get -o out "$HOME/vault.7z" contract.pdf statement-1.pdf statement-2.pdf statement-3.pdf \
    statement-4.pdf statement-5.pdf >/dev/null
same_tree snap:all out

step "restart, merge again with one stdin line"
restart_daemon
vault_sha=$(sha "$HOME/vault.7z")
lk --password-stdin merge "$HOME/dl/archive.7z" "$HOME/vault.7z" <<<"$(pw "$P")" >/dev/null
assert_ls "$HOME/vault.7z" "${statements}contract.pdf file 31337"
mkdir out2
lkn get -o out2 "$HOME/vault.7z" contract.pdf statement-1.pdf statement-2.pdf statement-3.pdf \
    statement-4.pdf statement-5.pdf >/dev/null
same_tree snap:all out2
eq "a re-merge leaves the vault as it was" "$vault_sha" "$(sha "$HOME/vault.7z")"

no_plaintext
