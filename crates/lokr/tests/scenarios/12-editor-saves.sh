#!/usr/bin/env bash
# tier: fast
# 12 Editor saves: an atomic save (write a temp, rename over the file) and a vim-style backup
# deleted before checkin leave the final bytes and no temp name in the archive.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/office/report.ods" report 12000
gen "$HOME/office/letter.odt" letter 8000
gen "$W/fx/report-saved.ods" report-saved 12500
gen "$W/fx/report-backup" report-backup 12000
mkdir -p "$W/expect"
cp -a "$HOME/office" "$W/expect/"

start_daemon
lk_add "$HOME/box.7z" "$HOME/office" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/office" office)"

step "save through a temp and a rename, with a backup file deleted before checkin"
dir=$(lkn checkout "$HOME/box.7z" 2>/dev/null)
cp "$W/fx/report-backup" "$dir/office/report.ods~"
cp "$W/fx/report-saved.ods" "$dir/office/x.tmp"
mv "$dir/office/x.tmp" "$dir/office/report.ods"
rm "$dir/office/report.ods~"
cp "$W/fx/report-saved.ods" "$W/expect/office/report.ods"
lkn checkin "$HOME/box.7z" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/office" office)"
mkdir out
lkn get -o out "$HOME/box.7z" office >/dev/null
same_tree "$W/expect/office" out/office

no_plaintext
