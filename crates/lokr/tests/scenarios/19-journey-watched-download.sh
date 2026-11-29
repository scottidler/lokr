#!/usr/bin/env bash
# tier: fast
# 19 Journey: a browser downloads into a watched folder, a `.part` written then renamed. With no
# key the watcher says it is waiting and how many files; an unlock archives the download.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
inbox="$HOME/work/downloads"
mkdir -p "$inbox"
cat >"$XDG_CONFIG_HOME/lokr/lokr.yml" <<YML
watch:
  - path: $inbox
    patterns: ["*.pdf"]
    archive: vault.7z
    debounce: 300ms
YML
archive="$inbox/vault.7z"
gen "$W/fx/statement.pdf" statement 262144
start_daemon

state_pending() {
    watcher | jq -r '"\(.state) \(.pending)"'
}
waiting_for_key() {
    [ "$(state_pending)" = "waiting for key 1" ]
}
archived() {
    gone "$inbox/statement.pdf" && [ -e "$archive" ] && [ "$(names "$archive")" = statement.pdf ]
}
watching() {
    [ "$(state_pending)" = "watching 0" ]
}

step "a download lands as a .part, then is renamed"
head -c 1024 "$W/fx/statement.pdf" >"$inbox/statement.pdf.part"
cp "$W/fx/statement.pdf" "$inbox/statement.pdf.part"
mv "$inbox/statement.pdf.part" "$inbox/statement.pdf"
sources "$inbox/statement.pdf"
wait_for "status shows the download waiting for the key" 20 waiting_for_key
eq "status names the fix" "lokr unlock $archive" "$(watcher | jq -r .fix)"
[ -e "$inbox/statement.pdf" ] || fail "the download was archived without the key"

step "unlock archives the download"
ok "unlock" lk --password-stdin unlock "$archive" <<<"$(pw "$P" "$P")"
wait_for "the download archived and its source gone" 20 archived
wait_for "the watcher shows watching with nothing pending" 20 watching

no_plaintext
