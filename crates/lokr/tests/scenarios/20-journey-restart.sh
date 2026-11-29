#!/usr/bin/env bash
# tier: fast
# 20 Journey: the daemon stops (a reboot, an upgrade). The CLI names the fix instead of a socket
# error. Once it is back the keys are gone, so `ls` asks once, and not again.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
printf '%%PDF-1.7 taxes' >taxes.pdf
start_daemon
ok "add" lk_add box.7z taxes.pdf <<<"$(pw "$P" "$P")"

step "the daemon stops"
stop_daemon_cleanly
failed "ls with no daemon" lk ls box.7z </dev/null
has "the error names the fix" "no lokr daemon at $XDG_RUNTIME_DIR/lokr/daemon.sock; run lokr daemon install, or lokr daemon start" "$ERR"

step "the daemon is back; ls asks once"
start_daemon
failed "ls after the restart, no password given" lk --password-stdin ls box.7z </dev/null
has "the restart dropped the key" "no password for" "$ERR"
ok "ls with the password" lk --password-stdin ls --format json box.7z <<<"$(pw "$P")"
eq "ls with the password lists the file" taxes.pdf "$(jq -r '.entries[].name' <<<"$OUT")"
eq "the second ls does not ask" taxes.pdf "$(names box.7z)"

no_plaintext
