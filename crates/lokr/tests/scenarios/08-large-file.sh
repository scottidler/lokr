#!/usr/bin/env bash
# tier: slow
# 08 Large file: one 1.1 GiB file goes in and comes back with the same hash. LZMA2 runs at about
# 2.9 MiB/s on incompressible data, so each call gets a long deadline.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
LK_TIMEOUT=1800

step "fixture: 1.1 GiB"
size=$((1100 * 1024 * 1024 + 7))
gen "$HOME/video/holiday.mp4" holiday "$size"
want=$(sha "$HOME/video/holiday.mp4")

start_daemon
step "add"
lk_add "$HOME/videos.7z" "$HOME/video/holiday.mp4" <<<"$(pw "$P" "$P")" >/dev/null
assert_ls "$HOME/videos.7z" "holiday.mp4 file $size"

step "get"
mkdir out
lkn get -o out "$HOME/videos.7z" holiday.mp4 >/dev/null
eq "holiday.mp4 bytes" "$want" "$(sha out/holiday.mp4)"

no_plaintext
