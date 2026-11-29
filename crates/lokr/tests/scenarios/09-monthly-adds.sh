#!/usr/bin/env bash
# tier: fast
# 09 Twelve monthly adds: each month's statement goes into one archive, and after every add the
# earlier statements still hold their bytes.
# shellcheck source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
sandbox

step "fixtures"
for m in 01 02 03 04 05 06 07 08 09 10 11 12; do
    gen "$W/fx/statement-2025-$m.pdf" "month-$m" $((30000 + 10#$m * 211))
done
snap months "$W/fx"

start_daemon
want=""
names=()
for m in 01 02 03 04 05 06 07 08 09 10 11 12; do
    step "month $m"
    name="statement-2025-$m.pdf"
    mkdir -p "$HOME/Downloads"
    cp "$W/fx/$name" "$HOME/Downloads/$name"
    if [ "$m" = 01 ]; then
        lk_add "$HOME/bank.7z" "$HOME/Downloads/$name" <<<"$(pw "$P" "$P")" >/dev/null
    else
        lk_add "$HOME/bank.7z" "$HOME/Downloads/$name" </dev/null >/dev/null
    fi
    names+=("$name")
    want+="$name file $((30000 + 10#$m * 211))"$'\n'
    assert_ls "$HOME/bank.7z" "$want"
    rm -rf out
    mkdir out
    lkn get -o out "$HOME/bank.7z" "${names[@]}" >/dev/null
    for got in "${names[@]}"; do
        eq "$got after month $m" "$(snap_sha months "$got")" "$(sha "out/$got")"
    done
done

no_plaintext
