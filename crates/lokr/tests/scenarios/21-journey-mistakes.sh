#!/usr/bin/env bash
# tier: fast
# 21 Journey: mistakes. A wrong password, a typo in `rm`, and a `get` onto a file that is already
# there: each is a one-line error that names the way out, and none of them changes anything.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures: an archive whose key the daemon does not hold"
printf '%%PDF-1.7 not really' >statement.pdf
start_daemon
ok "add" lk_add box.7z statement.pdf <<<"$(pw "$P" "$P")"
ok "lock" lk lock box.7z </dev/null

step "a wrong password, then the right one"
failed "wrong password" lk --password-stdin ls box.7z <<<"$(pw "$WRONG")"
has "the error says so" "wrong password" "$ERR"
ok "right password" lk --password-stdin ls --format json box.7z <<<"$(pw "$P")"
eq "the right password lists" statement.pdf "$(jq -r '.entries[].name' <<<"$OUT")"

step "a typo in rm"
failed "typo" lk rm box.7z statment.pdf </dev/null
has "the error suggests the name" "statment.pdf matches no entry in ~/work/box.7z; did you mean statement.pdf?" "$ERR"
eq "a typo removes nothing" statement.pdf "$(names box.7z)"

step "get onto a file that is already there"
printf 'my own copy' >statement.pdf
failed "get onto a file" lk get box.7z statement.pdf </dev/null
# shellcheck disable=SC2088 # the literal ~ lokr prints
has "the error names the file" "~/work/statement.pdf already exists; lokr get never overwrites" "$ERR"
eq "the user's file keeps its bytes" "my own copy" "$(cat statement.pdf)"

rm statement.pdf
no_plaintext
