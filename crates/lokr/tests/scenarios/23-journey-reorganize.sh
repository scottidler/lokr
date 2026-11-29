#!/usr/bin/env bash
# tier: fast
# 23 Journey: reorganize an archive with `mv`. Move a folder into a new year folder, rename one
# photo, and get it back out byte for byte under its new name. The old names are gone from `ls`.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
trip="$HOME/pictures/trip"
gen "$trip/IMG_0001.jpg" img-7 32768
gen "$trip/IMG_0002.jpg" img-8 16384
first_sha=$(sha "$trip/IMG_0001.jpg")
start_daemon
ok "add folder" lk_add box.7z "$trip" <<<"$(pw "$P" "$P")"

step "mv the folder into a year"
ok "mv into a year" lk mv box.7z trip 2024/ </dev/null
starts "mv counts what it moved" $'~/work/box.7z: moved 3\n' "$OUT"
has "mv names each move" $'  trip/IMG_0001.jpg -> 2024/trip/IMG_0001.jpg\n' "$OUT"

step "mv renames one photo"
ok "mv rename" lk mv box.7z 2024/trip/IMG_0001.jpg 2024/trip/beach.jpg </dev/null
eq "mv rename's lines" $'~/work/box.7z: moved 1\n  2024/trip/IMG_0001.jpg -> 2024/trip/beach.jpg\n' "$OUT"
eq "ls after the moves" "$(printf '%s\n' 2024 2024/trip 2024/trip/IMG_0002.jpg 2024/trip/beach.jpg)" \
    "$(names box.7z)"

step "mv onto a taken name moves nothing"
failed "mv onto a taken name" lk mv box.7z 2024/trip/beach.jpg 2024/trip/IMG_0002.jpg </dev/null
eq "the taken-name error" \
    $'Error: 2024/trip/IMG_0002.jpg already exists in ~/work/box.7z; nothing was moved\n' "$ERR"

step "get the photo under its new name"
mkdir out
ok "get renamed" lk get -o "$PWD/out" box.7z 2024/trip/beach.jpg </dev/null
eq "the renamed photo keeps its bytes" "$first_sha" "$(sha out/beach.jpg)"

no_plaintext
