#!/usr/bin/env bash
# tier: fast
# 11 Checkout edit, new and delete: a plain checkin keeps a deleted entry, `checkin --prune`
# removes it, and a prune after the archive changed during the checkout writes nothing.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/work/report.txt" report 3000
gen "$HOME/work/data.csv" data 5000
gen "$HOME/work/one.log" one-log 800
gen "$W/fx/report-v2.txt" report-v2 3300
gen "$W/fx/summary.txt" summary 600
gen "$W/fx/receipt.pdf" receipt 7000
mkdir -p "$W/expect"
cp -a "$HOME/work" "$W/expect/"

start_daemon
lk_add "$HOME/box.7z" "$HOME/work" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/work" work)"

check_box() {
    assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/work" work)"
    rm -rf out
    mkdir out
    lkn get -o out "$HOME/box.7z" work >/dev/null
    same_tree "$W/expect/work" out/work
}

step "run 1: edit, new, delete; plain checkin keeps the deleted entry"
dir=$(lkn checkout "$HOME/box.7z" 2>/dev/null)
cp "$W/fx/report-v2.txt" "$dir/work/report.txt"
cp "$W/fx/summary.txt" "$dir/work/summary.txt"
rm "$dir/work/one.log"
cp "$W/fx/report-v2.txt" "$W/expect/work/report.txt"
cp "$W/fx/summary.txt" "$W/expect/work/summary.txt"
lkn checkin "$HOME/box.7z" >/dev/null
gone "$dir" || fail "checkin left $dir"
check_box

step "run 2: delete, checkin --prune removes it"
dir=$(lkn checkout "$HOME/box.7z" 2>/dev/null)
rm "$dir/work/one.log"
rm "$W/expect/work/one.log"
lkn checkin --prune "$HOME/box.7z" >/dev/null
gone "$dir" || fail "checkin --prune left $dir"
check_box

step "run 3: the archive changes during the checkout; checkin --prune writes nothing"
dir=$(lkn checkout "$HOME/box.7z" 2>/dev/null)
rm "$dir/work/data.csv"
mkdir -p "$HOME/later"
cp "$W/fx/receipt.pdf" "$HOME/later/receipt.pdf"
lk_add "$HOME/box.7z" "$HOME/later/receipt.pdf" </dev/null >/dev/null
box_sha=$(sha "$HOME/box.7z")
fails "checkin --prune of a changed archive" lkn checkin --prune "$HOME/box.7z"
eq "a refused prune leaves the archive as it was" "$box_sha" "$(sha "$HOME/box.7z")"
[ -d "$dir/work" ] || fail "a refused prune removed the checkout dir"
lkn checkin "$HOME/box.7z" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect/work" work)
receipt.pdf file 7000"
rm -rf out
mkdir out
lkn get -o out "$HOME/box.7z" work receipt.pdf >/dev/null
same_tree "$W/expect/work" out/work
eq "receipt.pdf bytes" "$(sha "$W/fx/receipt.pdf")" "$(sha out/receipt.pdf)"

no_plaintext
