#!/usr/bin/env bash
# tier: fast
# 06 Photo library: 300 small photos in nested dirs, two of them named IMG_0001.jpg, go in as one
# tree and come back as the same tree.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
lib="$HOME/Pictures/library"
n=0
for year in 2023 2024 2025; do
    for album in beach city family hiking snow; do
        for _ in $(seq 1 20); do
            [ "$n" -lt 298 ] || break
            n=$((n + 1))
            gen "$lib/$year/$album/IMG_$(printf '%04d' $((n + 1))).jpg" "photo-$n" $((2048 + (n * 37) % 4096))
        done
    done
done
gen "$lib/2023/beach/IMG_0001.jpg" photo-0a 3333
gen "$lib/2025/snow/IMG_0001.jpg" photo-0b 3334
mkdir -p "$lib/2025/unsorted"
eq "photo count" 300 "$(find "$lib" -type f | wc -l)"
snap library "$lib"
want=$(ls_tree "$lib" library)

start_daemon
step "add the library"
lk_add "$HOME/photos.7z" "$lib" <<<"$(pw "$P" "$P")" >/dev/null
gone "$lib" || fail "the library is still on disk"
assert_ls "$HOME/photos.7z" "$want"

step "get the library"
mkdir out
lkn get -o out "$HOME/photos.7z" library >/dev/null
same_tree snap:library out/library

step "two IMG_0001.jpg at once land on one target: refused, nothing written"
mkdir out2
fails "get of two IMG_0001.jpg" lkn get -o out2 "$HOME/photos.7z" library/2023/beach/IMG_0001.jpg \
    library/2025/snow/IMG_0001.jpg
eq "out2 stays empty" "" "$(ls -A out2)"

step "one at a time"
mkdir out3 out4
lkn get -o out3 "$HOME/photos.7z" library/2023/beach/IMG_0001.jpg >/dev/null
lkn get -o out4 "$HOME/photos.7z" library/2025/snow/IMG_0001.jpg >/dev/null
eq "beach IMG_0001" "$(snap_sha library 2023/beach/IMG_0001.jpg)" "$(sha out3/IMG_0001.jpg)"
eq "snow IMG_0001" "$(snap_sha library 2025/snow/IMG_0001.jpg)" "$(sha out4/IMG_0001.jpg)"
assert_ls "$HOME/photos.7z" "$want"

no_plaintext
