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

# Runs a shell command as root with the volumes writable, to prepare or change files.
as_root() {
    "$engine" run --rm --user 0 --entrypoint sh -v "$name-data:/data" -v "$name-music:/music" \
        "$1" -c "$2"
}

# Whether the input contains a pattern. Reads all of it first: "| grep -q" stops at the first match,
# and pipefail then reports a failure if the command before it is still writing.
contains() {
    local text
    text=$(cat)
    grep -q -- "$1" <<< "$text"
}

# The answer of a Subsonic method.
rest() {
    "$engine" exec "$name" wget -q -O - "http://127.0.0.1:4533/rest/$1&apiKey=$key"
}

# The ID of the song with this title.
song() {
    rest "search3?query=$1" | grep -o 'id="tr-[0-9]*"' | sed -n 1p | cut -d '"' -f 2
}

# How many ffmpeg processes run, ended ones that nobody waited for included.
ffmpegs() {
    "$engine" exec "$name" sh -c 'cat /proc/[0-9]*/comm 2>/dev/null | grep -c "^ffmpeg$" || true'
}

# Waits until the log contains a text.
logged() {
    for _ in $(seq 40); do
        if "$engine" logs "$name" 2>&1 | contains "$1"; then return; fi
        sleep 0.25
    done
    return 1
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

# Nobody but root may use this folder, like a host folder that was created by the engine.
if output=$("$engine" run --rm "${restricted[@]}" -e RUSTONIC_DATA_DIR=/root/data "$image" 2>&1); then
    fail "a data folder without permissions did not stop startup"
fi
[[ $output == *data_dir*"PERMISSION DENIED"*"user ${user%:*}"* ]] \
    || fail "the message does not explain the missing permission: $output"
pass "a missing permission stops startup and is explained"

start
pass "starts read-only, without capabilities and as an arbitrary user"
"$engine" logs "$name" 2>&1 | contains 'migrations applied: [1-9]' || fail "the database was not created"
"$engine" exec "$name" wget -q -O - http://127.0.0.1:4533/health | contains '"ok"' \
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

stop "SIGTERM stops it when idle"
"$engine" rm "$name" >/dev/null

# A large song, a long one, one that the server may not read, and an API key, as there is no provider here.
key=rustonic_container-check
hash=$(printf %s "$key" | sha256sum | cut -d ' ' -f 1)
as_root "$image" "ffmpeg -v error -f lavfi -i sine=duration=120:sample_rate=192000 /music/large.wav \
    && ffmpeg -v error -f lavfi -i sine=duration=5400:sample_rate=8000 -c:a pcm_u8 /music/long.wav \
    && ffmpeg -v error -f lavfi -i sine=duration=1 /music/private.wav && chmod 600 /music/private.wav \
    && echo '[00:01.00]Hello' > /music/large.lrc && chmod 600 /music/large.lrc"
as_root "$(sed -n 's/^FROM //p' Containerfile | tail -n 1)" "apk add --no-cache sqlite >/dev/null \
    && sqlite3 /data/rustonic.db \"
        INSERT INTO users (id, issuer, subject, username, display_name, created_at)
            VALUES (1, 'check', 'check', 'check', 'check', 1);
        INSERT INTO api_keys (user_id, name, key_hash, created_at) VALUES (1, 'check', x'$hash', 1);\" \
    && chown $user /data/rustonic.db*"
start
logged "scan finished" || fail "the library was not scanned"
logged "cannot read /music/private.wav: PERMISSION DENIED.*user ${user%:*}.*user 0 .*mode 600" \
    || fail "the log does not explain that a song may not be read"
pass "a song without permissions is explained in the log"

large=$(song large)
long=$(song long)
[ -n "$large" ] && [ -n "$long" ] || fail "the songs are not in the library"

rest "getLyricsBySongId?id=$large" | contains "no permission" \
    || fail "the app is not told that the lyrics may not be read"
logged "cannot read the lyrics in /music/large.lrc: PERMISSION DENIED.*mode 600" \
    || fail "the log does not explain that the lyrics may not be read"
as_root "$image" "chmod 644 /music/large.lrc"
rest "getLyricsBySongId?id=$large" | contains '<line start="1000">Hello</line>' \
    || fail "the lyrics are not shown"
pass "lyrics are read, and a missing permission is explained"

for conversion in mp3:0:120 mp3:100:20 opus:0:120 opus:100:20; do
    IFS=: read -r format offset length <<< "$conversion"
    file=/cache/converted.$format
    "$engine" exec "$name" sh -c "wget -q -O $file \
        'http://127.0.0.1:4533/rest/stream?id=$large&format=$format&timeOffset=$offset&apiKey=$key'"
    codec=$("$engine" exec "$name" ffprobe -v error -show_entries stream=codec_name -of csv=p=0 "$file")
    [ "$codec" = "$format" ] || fail "$conversion gave $codec"
    # One second of this output has 16,000 bytes.
    bytes=$("$engine" exec "$name" sh -c \
        "ffmpeg -v error -i $file -ac 1 -ar 8000 -f s16le pipe:1 | wc -c")
    [ $(((bytes + 8000) / 16000)) = "$length" ] || fail "$conversion has $bytes bytes of audio"
done
pass "MP3 and Opus play from the start and from an offset"

"$engine" exec -d "$name" timeout 3 wget -q -O /dev/null \
    "http://127.0.0.1:4533/rest/stream?id=$long&format=opus&apiKey=$key"
sleep 1.5
[ "$(ffmpegs)" = 1 ] || fail "ffmpeg does not run during a conversion"
sleep 3.5
[ "$(ffmpegs)" = 0 ] || fail "ffmpeg still runs after the client has gone"
pass "disconnecting ends ffmpeg"

# The client reads the start of the song and then nothing, so the stream stays open.
"$engine" exec -d "$name" sh -c \
    "(printf 'GET /rest/stream?id=$large&apiKey=$key HTTP/1.1\r\nHost: localhost\r\n\r\n'; sleep 60) \
        | nc 127.0.0.1 4533 | (head -c 15 > /cache/answer; sleep 60)"
sleep 1
"$engine" exec "$name" grep -q "HTTP/1.1 200" /cache/answer || fail "the song is not streamed"
stop "SIGTERM stops it in time during a stream"
logged "closing connections that are still open" || fail "the stream was not open any more"

# Changing the mode does not change the file's modification time.
"$engine" rm "$name" >/dev/null
as_root "$image" "chmod 644 /music/private.wav"
start
logged "scan finished" || fail "the library was not scanned"
private=$(song private)
[ -n "$private" ] || fail "the song was not scanned again"
pass "a song is found once its permissions are corrected"
as_root "$image" "chmod 600 /music/private.wav"
rest "stream?id=$private" | contains "no permission" || fail "the app is not told about the permission"
logged "cannot play /music/private.wav: PERMISSION DENIED" || fail "the log does not explain it"
pass "playing a song without permissions is explained"
"$engine" exec -d "$name" wget -q -O /dev/null \
    "http://127.0.0.1:4533/rest/stream?id=$long&format=opus&apiKey=$key"
sleep 1
[ "$(ffmpegs)" = 1 ] || fail "ffmpeg does not run during a conversion"
stop "SIGTERM stops it in time during a conversion"

"$engine" rm "$name" >/dev/null
"$engine" volume rm "$name-cache" >/dev/null
create_volume cache
start
"$engine" logs "$name" 2>&1 | contains 'migrations applied: 0' || fail "the data did not survive"
pass "data survives a new container, and an empty /cache does no harm"
stop "SIGTERM stops the new container"

# A clean machine has nothing but the image, the configuration, the music and the backup.
"$engine" rm "$name" >/dev/null
start
rest "createPlaylist?name=Restored" | contains 'status="ok"' || fail "the playlist was not created"
"$engine" exec "$name" rustonic backup /cache/backup.db >/dev/null || fail "the backup failed"
[ "$("$engine" exec "$name" stat -c %a /cache/backup.db)" = 600 ] || fail "others can read the backup"
stop "SIGTERM stops it after a backup"
"$engine" rm "$name" >/dev/null
"$engine" volume rm "$name-data" >/dev/null
create_volume data
"$engine" run --rm "${restricted[@]}" --entrypoint cp "$image" /cache/backup.db /data/rustonic.db
start
"$engine" logs "$name" 2>&1 | contains 'migrations applied: 0' || fail "the backup was not used"
rest "getPlaylists?v=1.16.1" | contains 'name="Restored"' || fail "the backup does not have the playlist"
pass "a backup made while running is restored on an empty data volume"
stop "SIGTERM stops the restored server"

echo "all container checks passed"
