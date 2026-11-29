#!/usr/bin/env bash
# tier: fast
# 05 Tax year: a year's folder goes into taxes.7z and is gone from disk; one form comes back to
# the top of the output dir, as `cp -r` lays it out.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/taxes/2025/w2.pdf" w2 48000
gen "$HOME/taxes/2025/1099-int.pdf" 1099-int 21000
gen "$HOME/taxes/2025/receipts/donation.pdf" donation 7000
snap y2025 "$HOME/taxes/2025"
want=$(ls_tree "$HOME/taxes/2025" 2025)

start_daemon
step "add the year"
lk_add "$HOME/taxes.7z" "$HOME/taxes/2025" <<<"$(pw "$P" "$P")" >/dev/null
gone "$HOME/taxes/2025" || fail "the source dir is still there"
assert_ls "$HOME/taxes.7z" "$want"

step "get one form"
mkdir out
lkn get -o out "$HOME/taxes.7z" 2025/w2.pdf >/dev/null
eq "out holds only w2.pdf" "w2.pdf" "$(ls -A out)"
eq "w2.pdf bytes" "$(snap_sha y2025 w2.pdf)" "$(sha out/w2.pdf)"

step "get the year"
mkdir out2
lkn get -o out2 "$HOME/taxes.7z" 2025 >/dev/null
same_tree snap:y2025 out2/2025
assert_ls "$HOME/taxes.7z" "$want"

no_plaintext
