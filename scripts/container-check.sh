#!/usr/bin/env bash
# Builds the image and tests the container contract.
# CONTAINER_ENGINE selects the engine (default: podman if installed, otherwise docker).
# Uses only options that Podman and Docker share, and volumes instead of host paths.
set -euo pipefail
cd "$(dirname "$0")/.."

# Git Bash on Windows would otherwise rewrite container paths such as /data.
export MSYS_NO_PATHCONV=1

if [ -z "${CONTAINER_ENGINE:-}" ]; then
    if command -v podman >/dev/null; then CONTAINER_ENGINE=podman; else CONTAINER_ENGINE=docker; fi
fi
engine=$CONTAINER_ENGINE
image=rustonic:check
name=rustonic-check-$$
volumes=(config data cache music)
user=23456:23456

pass() { echo "ok    $1"; }
fail() {
    echo "FAIL  $1" >&2
    "$engine" logs "$name" >&2 || true
    exit 1
}

cleanup() {
    "$engine" rm -f "$name" >/dev/null 2>&1 || true
    for volume in "${volumes[@]}"; do
        "$engine" volume rm -f "$name-$volume" >/dev/null 2>&1 || true
    done
}
trap cleanup EXIT

# The restrictions and mounts every container in this script gets.
restricted=(
    --read-only --cap-drop ALL --security-opt no-new-privileges --user "$user"
    -v "$name-config:/config:ro" -v "$name-data:/data" -v "$name-cache:/cache"
    -v "$name-music:/music:ro"
    -e RUSTONIC_OIDC__CLIENT_SECRET_FILE=/config/secret
)

# Creates a volume that only the arbitrary user can write to. It must not be empty, because an
# engine gives an empty volume the owner of the directory in the image when it is mounted.
create_volume() {
    "$engine" volume create "$name-$1" >/dev/null
    "$engine" run --rm --user 0 --entrypoint sh -v "$name-$1:/volume" "$image" \
        -c "touch /volume/.keep && chown $user /volume"
}

start() {
    "$engine" run -d --name "$name" "${restricted[@]}" "$image" >/dev/null
    for _ in $(seq 30); do
        if "$engine" exec "$name" rustonic healthcheck >/dev/null 2>&1; then return; fi
        sleep 0.5
    done
    fail "the server did not become healthy"
}

# Sends SIGTERM and checks the exit code and the time it took.
stop() {
    local begin=$SECONDS code
    "$engine" stop -t 30 "$name" >/dev/null
    local elapsed=$((SECONDS - begin))
    code=$("$engine" inspect -f '{{.State.ExitCode}}' "$name")
    [ "$code" = 0 ] || fail "$1: exit code $code"
    [ "$elapsed" -lt 10 ] || fail "$1: took $elapsed seconds"
    pass "$1"
}

"$engine" build -f Containerfile -t "$image" .
pass "the image builds"

for volume in "${volumes[@]}"; do create_volume "$volume"; done
"$engine" run --rm -i --user 0 --entrypoint sh -v "$name-config:/config" "$image" \
    -c 'cat > /config/config.toml && echo s3cret > /config/secret' < config.example.toml

[ "$("$engine" run --rm --entrypoint id "$image" -u)" != 0 ] || fail "the default user is root"
pass "the default user is not root"

"$engine" run --rm --entrypoint sh "$image" -c '! command -v cargo && ! command -v rustc' \
    || fail "the image contains the Rust toolchain"
pass "the image does not contain the Rust toolchain"

if output=$("$engine" run --rm "${restricted[@]}" -e RUSTONIC_PUBLIC_URL=music "$image" 2>&1); then
    fail "an invalid setting did not stop startup"
fi
[[ $output == *public_url* ]] || fail "the message does not name the setting: $output"
pass "an invalid setting stops startup and is named"

start
pass "starts read-only, without capabilities and as an arbitrary user"
"$engine" logs "$name" 2>&1 | grep -q 'migrations applied: [1-9]' || fail "the database was not created"
"$engine" exec "$name" wget -q -O - http://127.0.0.1:4533/health | grep -q '"ok"' \
    || fail "/health does not answer"
pass "/health answers"

for codec in libmp3lame:mp3 libopus:opus; do
    file=/cache/test.${codec#*:}
    "$engine" exec "$name" ffmpeg -v error -f lavfi -i sine=duration=1 -c:a "${codec%:*}" "$file" \
        || fail "ffmpeg cannot encode ${codec#*:}"
    "$engine" exec "$name" ffmpeg -v error -i "$file" -f null - \
        || fail "ffmpeg cannot read its own ${codec#*:} file"
    pass "ffmpeg encodes ${codec#*:}"
done

# A request that never ends stands in for a stream until milestone 6 adds real ones.
"$engine" exec -d "$name" sh -c \
    '(printf "GET /health HTTP/1.1\r\nHost: localhost\r\n"; sleep 60) | nc 127.0.0.1 4533'
sleep 1
stop "SIGTERM stops it in time while a request is open"

"$engine" rm "$name" >/dev/null
"$engine" volume rm "$name-cache" >/dev/null
create_volume cache
start
"$engine" logs "$name" 2>&1 | grep -q 'migrations applied: 0' || fail "the data did not survive"
pass "data survives a new container, and an empty /cache does no harm"
stop "SIGTERM stops it when idle"

echo "all container checks passed"
