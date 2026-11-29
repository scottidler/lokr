#!/usr/bin/env bash
# tier: fast
# 02 Checkout with automatic cleanup: an edit and a new file in a checkout reach the archive at
# expiry, and the plaintext is gone; then the same through `checkin <archive>`, at once; then a
# checkout whose archive is locked at expiry is deleted, edit included, and the archive untouched.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
gen "$HOME/docs/plan.txt" plan 4000
gen "$HOME/docs/budget.ods" budget 9000
gen "$W/fx/plan-v2.txt" plan-v2 4500
gen "$W/fx/minutes.txt" minutes 1200
gen "$W/fx/plan-v3.txt" plan-v3 4700
gen "$W/fx/agenda.txt" agenda 800
cp -a "$HOME/docs" "$W/expect-docs"
snap docs "$HOME/docs"

start_daemon
lk_add "$HOME/box.7z" "$HOME/docs" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect-docs" docs)"

step "checkout for 10s, edit one file and add one"
dir=$(lkn checkout "$HOME/box.7z" --for 10s 2>/dev/null)
same_tree snap:docs "$dir/docs"
cp "$W/fx/plan-v2.txt" "$dir/docs/plan.txt"
cp "$W/fx/minutes.txt" "$dir/docs/minutes.txt"
cp "$W/fx/plan-v2.txt" "$W/expect-docs/plan.txt"
cp "$W/fx/minutes.txt" "$W/expect-docs/minutes.txt"

wait_for "the checkout expired and its dir is gone" 30 gone "$dir"
wait_for "status shows no checkout" 10 no_checkouts
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect-docs" docs)"
mkdir out
lkn get -o out "$HOME/box.7z" docs >/dev/null
same_tree "$W/expect-docs" out/docs
no_plaintext

step "checkout, edit, checkin by archive"
dir=$(lkn checkout "$HOME/box.7z" --for 1h 2>/dev/null)
cp "$W/fx/plan-v3.txt" "$dir/docs/plan.txt"
cp "$W/fx/agenda.txt" "$dir/docs/agenda.txt"
cp "$W/fx/plan-v3.txt" "$W/expect-docs/plan.txt"
cp "$W/fx/agenda.txt" "$W/expect-docs/agenda.txt"
lkn checkin "$HOME/box.7z" >/dev/null
gone "$dir" || fail "checkin left the checkout dir $dir"
no_checkouts || fail "checkin left a checkout"
assert_ls "$HOME/box.7z" "$(ls_tree "$W/expect-docs" docs)"
mkdir out2
lkn get -o out2 "$HOME/box.7z" docs >/dev/null
same_tree "$W/expect-docs" out2/docs

step "lock the archive, then let the checkout expire: it is deleted, edit and all"
cp "$HOME/box.7z" "$W/box-before.7z"
dir=$(lkn checkout "$HOME/box.7z" --for 5s 2>/dev/null)
echo "never saved" >"$dir/docs/scratch.txt"
lkn lock "$HOME/box.7z" >/dev/null
wait_for "the expired checkout is deleted" 30 gone "$dir"
wait_for "status shows no checkout" 10 no_checkouts
cmp -s "$HOME/box.7z" "$W/box-before.7z" || fail "an expiry with no key wrote to the archive"

no_plaintext
