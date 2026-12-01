#!/usr/bin/env bash
# tier: fast
# 13 Merge with different passwords and a clash: old.7z (Q) merges into vault.7z (P) with both
# passwords on stdin; a same-named entry with other bytes is kept as .lokr-<8hex>, and old.7z is
# deleted. A SRC with a live checkout is refused until it is checked in. One merge takes DST
# first and several SRCs, and stops at the first SRC that fails.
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

step "restart, merge with SRC then DST password on stdin"
restart_daemon
lk --password-stdin merge "$HOME/vault.7z" "$HOME/old.7z" <<<"$(pw "$Q" "$P")" >/dev/null
assert_ls "$HOME/vault.7z" "shared.txt file 1500
same.txt file 900
vault-only.pdf file 4000
old-only.pdf file 4400
$kept file 1600"
gone "$HOME/old.7z" || fail "merge left SRC $HOME/old.7z"

step "every source file comes back from the vault"
mkdir out
lkn get -o out "$HOME/vault.7z" shared.txt same.txt vault-only.pdf old-only.pdf "$kept" >/dev/null
eq "vault shared.txt" "$(snap_sha new shared.txt)" "$(sha out/shared.txt)"
eq "same.txt" "$(snap_sha new same.txt)" "$(sha out/same.txt)"
eq "vault-only.pdf" "$(snap_sha new vault-only.pdf)" "$(sha out/vault-only.pdf)"
eq "old-only.pdf" "$(snap_sha old old-only.pdf)" "$(sha out/old-only.pdf)"
eq "old shared.txt as $kept" "$old_shared" "$(sha "out/$kept")"

step "a merge of a checked-out SRC is refused, then goes through after the checkin"
gen "$HOME/fresh/fresh-only.txt" fresh-only 700
lk_add "$HOME/fresh.7z" "$HOME/fresh/fresh-only.txt" <<<"$(pw "$Q" "$Q")" >/dev/null
ok "checkout" lkn checkout "$HOME/fresh.7z"
fresh_sha=$(sha "$HOME/fresh.7z")
vault_sha=$(sha "$HOME/vault.7z")
failed "merge of a checked-out SRC" lkn merge "$HOME/vault.7z" "$HOME/fresh.7z"
# shellcheck disable=SC2088 # the CLI shows the home dir as a literal ~
has "the refusal is rm's line" "~/fresh.7z has a live checkout (" "$ERR"
has "the refusal says what to do" "); check it in first" "$ERR"
eq "SRC is unchanged" "$fresh_sha" "$(sha "$HOME/fresh.7z")"
eq "the vault is unchanged" "$vault_sha" "$(sha "$HOME/vault.7z")"
ok "checkin" lkn checkin "$HOME/fresh.7z"
ok "merge after the checkin" lkn merge "$HOME/vault.7z" "$HOME/fresh.7z"
gone "$HOME/fresh.7z" || fail "merge left SRC $HOME/fresh.7z"
lkn ls "$HOME/vault.7z" | grep -q 'fresh-only.txt' || fail "the vault lacks fresh-only.txt"

step "one merge takes DST first, then several SRCs, and deletes each"
gen "$HOME/multi/a-only.txt" a-only 300
gen "$HOME/multi/b-only.txt" b-only 400
lk_add "$HOME/a.7z" "$HOME/multi/a-only.txt" <<<"$(pw "$Q" "$Q")" >/dev/null
lk_add "$HOME/b.7z" "$HOME/multi/b-only.txt" <<<"$(pw "$Q" "$Q")" >/dev/null
ok "merge two SRCs" lkn merge "$HOME/vault.7z" "$HOME/a.7z" "$HOME/b.7z"
eq "one merge line per SRC, in order" \
    "merged ~/a.7z into ~/vault.7z: added 1, renamed 0, deduped 0
merged ~/b.7z into ~/vault.7z: added 1, renamed 0, deduped 0
" "$OUT"
gone "$HOME/a.7z" || fail "merge left SRC $HOME/a.7z"
gone "$HOME/b.7z" || fail "merge left SRC $HOME/b.7z"
lkn ls "$HOME/vault.7z" | grep -q 'a-only.txt' || fail "the vault lacks a-only.txt"
lkn ls "$HOME/vault.7z" | grep -q 'b-only.txt' || fail "the vault lacks b-only.txt"

step "a failed SRC stops the merge: earlier SRCs are consumed, later ones untouched"
gen "$HOME/multi/c-only.txt" c-only 500
gen "$HOME/multi/d-only.txt" d-only 600
lk_add "$HOME/c.7z" "$HOME/multi/c-only.txt" <<<"$(pw "$Q" "$Q")" >/dev/null
lk_add "$HOME/d.7z" "$HOME/multi/d-only.txt" <<<"$(pw "$Q" "$Q")" >/dev/null
d_sha=$(sha "$HOME/d.7z")
failed "merge with a missing SRC" lkn merge "$HOME/vault.7z" "$HOME/c.7z" "$HOME/missing.7z" "$HOME/d.7z"
# shellcheck disable=SC2088 # the CLI shows the home dir as a literal ~
has "the error names where it stopped and what was not merged" \
    "stopped at ~/missing.7z; not merged: ~/d.7z: no archive at ~/missing.7z" "$ERR"
gone "$HOME/c.7z" || fail "merge left SRC $HOME/c.7z"
eq "the SRC after the failure is untouched" "$d_sha" "$(sha "$HOME/d.7z")"

no_plaintext
