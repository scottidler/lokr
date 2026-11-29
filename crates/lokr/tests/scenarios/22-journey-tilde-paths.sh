#!/usr/bin/env bash
# tier: fast
# 22 Journey: a person reads paths under the home dir as `~/...` on every line lokr or the daemon
# writes; a script reads canonical paths from JSON and from checkout's stdout.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
inbox="$HOME/work/inbox"
mkdir -p "$inbox"
cat >"$XDG_CONFIG_HOME/lokr/lokr.yml" <<YML
watch:
  - path: $inbox
    patterns: ["*.pdf"]
    archive: vault.7z
    debounce: 1h
YML
printf 'quarterly\n' >report.txt
start_daemon
canonical="$HOME/box.7z"
fresh="$HOME/fresh.7z"

step "add and unlock print ~ paths"
ok "add" lk_add "$canonical" report.txt <<<"$(pw "$P" "$P")"
eq "add's lines" $'~/box.7z: added 1, replaced 0, unchanged 0\n  report.txt\n' "$OUT"
# The wire carries the canonical identity, the line shows `~`: a `~` sent to the daemon would be
# refused as not absolute.
ok "unlock new" lk --password-stdin unlock "$fresh" <<<"$(pw "$P" "$P")"
eq "unlock's line" $'unlocked ~/fresh.7z (new: the first add creates it with this password)\n' "$OUT"

step "checkout: canonical dir on stdout, ~ on stderr"
ok "checkout" lk checkout "$canonical" </dev/null
starts "checkout's stdout is the canonical dir" "$XDG_RUNTIME_DIR/lokr/checkouts" "$OUT"
has "checkout's stderr names the archive with ~" " of ~/box.7z expires " "$ERR"
# shellcheck disable=SC2016 # literal backticks lokr prints
has "checkout's stderr names the checkin with ~" '`lokr checkin ~/box.7z`' "$ERR"

step "status: yaml shows ~, json shows canonical paths"
ok "status yaml" lk status --format yaml </dev/null
yaml=$OUT
has "yaml unlocked box" $'- ~/box.7z\n' "$yaml"
has "yaml unlocked fresh" $'- ~/fresh.7z\n' "$yaml"
has "yaml checkout archive" $'archive: ~/box.7z\n' "$yaml"
has "yaml watcher path" $'path: ~/work/inbox\n' "$yaml"
has "yaml watcher archive" $'archive: ~/work/inbox/vault.7z\n' "$yaml"
has "yaml watcher fix" $'fix: lokr unlock ~/work/inbox/vault.7z\n' "$yaml"
lacks "yaml never spells the home dir out" "$HOME" "$yaml"

ok "status json" lk status --format json </dev/null
json=$OUT
eq "json unlocked holds both canonical paths" 2 \
    "$(jq --arg a "$canonical" --arg b "$fresh" '[.unlocked[] | select(. == $a or . == $b)] | length' <<<"$json")"
eq "json unlocked has no ~" 0 "$(jq '[.unlocked[] | select(contains("~"))] | length' <<<"$json")"
eq "json checkout archive" "$canonical" "$(jq -r '.checkouts[0].archive' <<<"$json")"
eq "json watcher path" "$inbox" "$(jq -r '.watchers[0].path' <<<"$json")"
eq "json watcher archive" "$inbox/vault.7z" "$(jq -r '.watchers[0].archive' <<<"$json")"
eq "json watcher fix" "lokr unlock $inbox/vault.7z" "$(jq -r '.watchers[0].fix' <<<"$json")"

ok "checkin" lk checkin "$canonical" </dev/null

step "a message the daemon builds names the archive the same way"
failed "ls of a missing archive" lk ls "$HOME/nope.7z" </dev/null
eq "the missing-archive error" $'Error: no archive at ~/nope.7z\n' "$ERR"

step "a sibling that only starts with the home dir's text is not under it"
printf 'memo\n' >memo.txt
HOME="$HOME/wor" ok "add beside a sibling home" lk_add side.7z memo.txt <<<"$(pw "$P" "$P")"
eq "add's line spells the path out" "$HOME/work/side.7z: added 1, replaced 0, unchanged 0"$'\n  memo.txt\n' "$OUT"

no_plaintext
