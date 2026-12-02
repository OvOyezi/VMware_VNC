#!/bin/sh
set -eu
directory=$(mktemp -d)
trap 'rm -f "$directory/request.json" "$directory/reply.json" "$directory/actual" "$directory/expected"; rmdir "$directory"' EXIT
printf '%s' '{"token":"local","text":"Café 中🙂","clipboard_backend":"x11"}' > "$directory/request.json"
./target/release/vmware-vnc-guest "$directory/request.json" "$directory/reply.json"
jq -e '.verified and .token == "local" and .backend == "xclip"' "$directory/reply.json"
printf '%s' 'Café 中🙂' > "$directory/expected"
xclip -out -selection clipboard -target UTF8_STRING > "$directory/actual"
cmp "$directory/expected" "$directory/actual"
