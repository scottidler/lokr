#!/usr/bin/env bash
# tier: fast
# 26 Key custody: a key is dropped by the idle timeout; machine sleep saves a checkout edit and
# drops every key; the screen lock of this uid's session drops every key; the lock of another
# uid's session does not. The fake logind (`logind_signal`) stands in for the machine.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

DAEMON_LOG="$XDG_DATA_HOME/lokr/logs/lokr-daemon.log"

unlocked_count() {
    lk status --format json | jq '.unlocked | length'
}

key_dropped() {
    [ "$(unlocked_count)" = 0 ]
}

# `logged N PATTERN`: the daemon log holds at least N lines containing PATTERN.
logged() {
    [ "$(grep -c -F -- "$2" "$DAEMON_LOG" 2>/dev/null || true)" -ge "$1" ]
}

unlock_box() {
    lk --password-stdin unlock "$HOME/box.7z" <<<"$(pw "$P")" >/dev/null
    eq "the key is cached" 1 "$(unlocked_count)"
}

step "fixtures"
gen "$HOME/docs/plan.txt" plan 4000
gen "$W/fx/plan-v2.txt" plan-v2 4500
snap docs "$HOME/docs"

step "idle-timeout 3s drops the key"
cat >"$XDG_CONFIG_HOME/lokr/lokr.yml" <<YAML
keys:
  idle-timeout: 3s
YAML
start_daemon
lk_add "$HOME/box.7z" "$HOME/docs" <<<"$(pw "$P" "$P")" >/dev/null
eq "the add cached the key" 1 "$(unlocked_count)"
wait_for "the idle timeout dropped the key" 20 key_dropped
failed "ls after the idle drop, no password" lkn ls "$HOME/box.7z"

step "a long idle-timeout, so only the signals can drop a key"
cat >"$XDG_CONFIG_HOME/lokr/lokr.yml" <<YAML
keys:
  idle-timeout: 1h
YAML
restart_daemon
wait_for "the daemon watches logind" 10 logged 1 "logind: watching sleep and screen lock"

step "sleep (SIGUSR1) saves a checkout edit, then drops the key"
unlock_box
dir=$(lkn checkout "$HOME/box.7z" --for 1h 2>/dev/null)
cp "$W/fx/plan-v2.txt" "$dir/docs/plan.txt"
logind_signal USR1
wait_for "the sleep save finished" 20 logged 1 "logind: sleep save done"
wait_for "the machine woke" 20 logged 1 "logind: woke up"
eq "sleep dropped every key" 0 "$(unlocked_count)"
unlock_box
# Read the archive before the checkin, so only the sleep save can have written the edit.
mkdir out
lkn get -o out "$HOME/box.7z" docs >/dev/null
cmp -s "$W/fx/plan-v2.txt" out/docs/plan.txt || fail "the sleep save did not write the edit to the archive"
lkn checkin "$HOME/box.7z" >/dev/null

step "screen lock of this uid's session (SIGUSR2) drops the key"
unlock_box
logind_signal USR2
wait_for "the screen lock dropped the key" 20 key_dropped
logged 1 "logind: screen lock dropped" || fail "the daemon did not log the screen lock"

step "screen lock of another uid's session (SIGHUP) does not"
unlock_box
logind_signal HUP
wait_for "the daemon ignored the other uid's lock" 20 logged 1 "; ignored"
eq "the other uid's lock left the key" 1 "$(unlocked_count)"

step "a lock on a session the daemon cannot read (SIGALRM) drops the key"
logind_signal ALRM
wait_for "the unreadable session's lock dropped the key" 20 key_dropped
logged 1 "cannot read the session" || fail "the daemon did not log the unreadable session"
no_plaintext
