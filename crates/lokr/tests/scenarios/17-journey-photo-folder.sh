#!/usr/bin/env bash
# tier: fast
# 17 Journey: lock a photo folder that lives outside the cwd, add one more photo later by its
# absolute path, see it by its file name, take it out, and remove it.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox
mkdir -p "$HOME/work"
cd "$HOME/work"

step "fixtures"
trip="$HOME/pictures/trip"
gen "$trip/IMG_0001.jpg" img-1 49152
gen "$trip/sub/IMG_0002.jpg" img-2 98304
gen "$HOME/camera/IMG_0100.jpg" img-100 204800
later_sha=$(sha "$HOME/camera/IMG_0100.jpg")
folder=$(printf '%s\n' trip trip/IMG_0001.jpg trip/sub trip/sub/IMG_0002.jpg)

start_daemon

step "add the folder by its absolute path"
ok "add folder" lk_add box.7z "$trip" <<<"$(pw "$P" "$P")"
has "add lists the photo under its folder name" $'  trip/IMG_0001.jpg\n' "$OUT"
gone "$trip" || fail "the folder is still there once it is archived"
eq "ls after the folder add" "$folder" "$(names box.7z)"

step "add one more photo by its absolute path"
ok "add photo" lk_add box.7z "$HOME/camera/IMG_0100.jpg" </dev/null
ends "add names the photo by its file name" $'\n  IMG_0100.jpg\n' "$OUT"
has "ls shows the photo" $'\nIMG_0100.jpg\n' $'\n'"$(names box.7z)"$'\n'

step "get the photo out"
mkdir out
ok "get" lk get -o "$PWD/out" box.7z IMG_0100.jpg </dev/null
eq "the photo comes back byte for byte" "$later_sha" "$(sha out/IMG_0100.jpg)"
eq "the photo is mode 0600" 600 "$(stat -c %a out/IMG_0100.jpg)"
eq "get writes only the one photo" IMG_0100.jpg "$(ls -A out)"

step "rm the photo"
ok "rm" lk rm box.7z IMG_0100.jpg </dev/null
has "rm names what it removed" $'removed 1\n  IMG_0100.jpg\n' "$OUT"
eq "ls after rm" "$folder" "$(names box.7z)"

no_plaintext
