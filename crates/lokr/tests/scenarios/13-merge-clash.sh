#!/usr/bin/env bash
# tier: fast
# 13 Merge with different passwords and a clash: old.7z (Q) merges into vault.7z (P) with both
# passwords on stdin; a same-named entry with other bytes is kept as .lokr-<8hex>.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/new/shared.txt" shared-vault 1500
gen "$HOME/new/same.txt" same 900
gen "$HOME/new/vault-only.pdf" vault-only 4000
gen "$HOME/old/shared.txt" shared-old 1600
gen "$HOME/old/same.txt" same 900
gen "$HOME/old/old-only.pdf" old-only 4400
snap new "$HOME/new"
snap old "$HOME/old"
old_shared=$(snap_sha old shared.txt)
kept="shared.lokr-${old_shared:0:8}.txt"

start_daemon
lk_add "$HOME/vault.7z" "$HOME/new/shared.txt" "$HOME/new/same.txt" "$HOME/new/vault-only.pdf" \
    <<<"$(pw "$P" "$P")" >/dev/null
lk_add "$HOME/old.7z" "$HOME/old/shared.txt" "$HOME/old/same.txt" "$HOME/old/old-only.pdf" \
    <<<"$(pw "$Q" "$Q")" >/dev/null
assert_ls "$HOME/vault.7z" "shared.txt file 1500
same.txt file 900
vault-only.pdf file 4000"
assert_ls "$HOME/old.7z" "shared.txt file 1600
same.txt file 900
old-only.pdf file 4400"
old_sha=$(sha "$HOME/old.7z")

step "restart, merge with SRC then DST password on stdin"
restart_daemon
lk --password-stdin merge "$HOME/old.7z" "$HOME/vault.7z" <<<"$(pw "$Q" "$P")" >/dev/null
assert_ls "$HOME/vault.7z" "shared.txt file 1500
same.txt file 900
vault-only.pdf file 4000
old-only.pdf file 4400
$kept file 1600"
eq "merge never writes SRC" "$old_sha" "$(sha "$HOME/old.7z")"

step "every source file comes back from the vault"
mkdir out
lkn get -o out "$HOME/vault.7z" shared.txt same.txt vault-only.pdf old-only.pdf "$kept" >/dev/null
eq "vault shared.txt" "$(snap_sha new shared.txt)" "$(sha out/shared.txt)"
eq "same.txt" "$(snap_sha new same.txt)" "$(sha out/same.txt)"
eq "vault-only.pdf" "$(snap_sha new vault-only.pdf)" "$(sha out/vault-only.pdf)"
eq "old-only.pdf" "$(snap_sha old old-only.pdf)" "$(sha out/old-only.pdf)"
eq "old shared.txt as $kept" "$old_shared" "$(sha "out/$kept")"

no_plaintext
