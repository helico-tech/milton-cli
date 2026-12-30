#!/bin/sh
set -eu

: "${MILTON_RECOVERY_CLI:?Set MILTON_RECOVERY_CLI to the absolute path of the built milton executable}"
filter=${1:-index::tests::recovery::compiled_cli::both_directions}

if output=$(cargo test --locked --lib "$filter" -- --ignored --exact --nocapture); then
    printf '%s\n' "$output"
else
    printf '%s\n' "$output" >&2
    exit 1
fi

for direction in forward reverse; do
    for boundary in prepared synced published completed; do
        count=$(printf '%s\n' "$output" | grep -Fxc "COMPILED CLI VERIFIED $direction $boundary" || :)
        if [ "$count" -ne 1 ]; then
            printf 'Expected one compiled CLI receipt: %s %s (got %s)\n' "$direction" "$boundary" "$count" >&2
            exit 1
        fi
    done
done
