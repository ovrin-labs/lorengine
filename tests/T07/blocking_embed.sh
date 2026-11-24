#!/bin/sh
# Planted command fixture only; bounded release/error handshake, no model.
request=$(cat)
printf '%s\n' "$request" | /usr/bin/jq --argjson pid "$$" '{pid:$pid,texts:(.texts|length)}' > "$1/entered.json"
printf 'batch\n' >> "$1/calls.txt"
count=0
while [ ! -f "$1/release" ]; do
    [ "$count" -lt 1000 ] || exit 3
    sleep .005
    count=$((count + 1))
done
[ ! -f "$1/fail" ] || exit 7
printf '%s\n' "$request" | /usr/bin/jq -c '.dimensions as $d | [.texts[] | [range($d) | 1.0]]'
