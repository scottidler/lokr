#!/usr/bin/env bash
# tier: fast
# 15 Wrong password and rotation: a wrong password changes nothing; `passwd` from a cold cache
# rotates the password; after `lock`, only the new password opens the archive. Every entry keeps
# its bytes.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/private/passport.pdf" passport 9000
gen "$HOME/private/keys/recovery.txt" recovery 300
gen "$W/fx/new.txt" new 444
snap private "$HOME/private"
want=$(ls_tree "$HOME/private" private)

start_daemon
lk_add "$HOME/vault.7z" "$HOME/private" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/vault.7z" "$want"

check_vault() {
    assert_ls "$HOME/vault.7z" "$want"
    rm -rf out
    mkdir out
    lkn get -o out "$HOME/vault.7z" private >/dev/null
    same_tree snap:private out/private
}

step "restart; a wrong password exits 1 and changes nothing"
restart_daemon
vault_sha=$(sha "$HOME/vault.7z")
mkdir -p "$HOME/inbox" "$W/miss"
cp "$W/fx/new.txt" "$HOME/inbox/new.txt"
fails "ls with a wrong password" lk --password-stdin ls --format json "$HOME/vault.7z" <<<"$(pw "$WRONG")"
fails "get with a wrong password" lk --password-stdin get -o "$W/miss" "$HOME/vault.7z" private <<<"$(pw "$WRONG")"
fails "add with a wrong password" lk --password-stdin add "$HOME/vault.7z" "$HOME/inbox/new.txt" <<<"$(pw "$WRONG")"
eq "a wrong password leaves the archive as it was" "$vault_sha" "$(sha "$HOME/vault.7z")"
[ -f "$HOME/inbox/new.txt" ] || fail "a refused add deleted its source"
eq "a refused get wrote nothing" "" "$(ls -A "$W/miss")"
eq "no key is cached" 0 "$(lk status --format json | jq '.unlocked | length')"

step "restart; passwd with old, new, new on stdin"
restart_daemon
lk --password-stdin passwd "$HOME/vault.7z" <<<"$(pw "$P" "$R" "$R")" >/dev/null
check_vault

step "lock; the old password fails, the new one opens it"
lk lock "$HOME/vault.7z" >/dev/null
fails "ls with the old password after lock" lk --password-stdin ls --format json "$HOME/vault.7z" <<<"$(pw "$P")"
lk --password-stdin ls --format json "$HOME/vault.7z" <<<"$(pw "$R")" >/dev/null
check_vault

rm "$HOME/inbox/new.txt"
no_plaintext
