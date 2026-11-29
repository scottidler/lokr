#!/usr/bin/env bash
# tier: fast
# 24 Journey: rotate a password after it may have leaked. After a restart nothing is cached, so
# `passwd` asks for the current password, then the new one twice. Afterwards only the new password
# opens the archive, and the photo comes back out byte for byte.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
gen passport.jpg passport 24576
first_sha=$(sha passport.jpg)
start_daemon
ok "add" lk_add box.7z passport.jpg <<<"$(pw "$P" "$P")"

step "restart; passwd on a cold cache"
stop_daemon_cleanly
start_daemon
ok "passwd on a cold cache" lk --password-stdin passwd box.7z <<<"$(pw "$P" "$R" "$R")"
eq "passwd's line" $'changed the password of ~/work/box.7z\n' "$OUT"
eq "the new key is cached" passport.jpg "$(names box.7z)"

step "lock; only the new password opens it"
ok "lock" lk lock box.7z </dev/null
failed "ls with the old password" lk --password-stdin ls box.7z <<<"$(pw "$P")"
eq "the old password's error" $'Error: wrong password for ~/work/box.7z\n' "$ERR"
ok "unlock with the new password" lk --password-stdin unlock box.7z <<<"$(pw "$R")"
mkdir out
ok "get" lk get -o "$PWD/out" box.7z passport.jpg </dev/null
eq "the photo keeps its bytes" "$first_sha" "$(sha out/passport.jpg)"

no_plaintext
