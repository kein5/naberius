#!/usr/bin/env bash
# Usage: bash tests/mock-mic.sh normal /absolute/new-directory
set -euo pipefail
umask 077
case ${1:-} in normal|unplug|default|mute|reconnect|soak) ;; *) exit 2 ;; esac
root=$(realpath -m -- "$2")
mkdir -- "$root"
mkdir "$root"/{home,run,tmp}
cd "$(dirname "$0")/.."
exec env -i PATH="$PATH" HOME="$root/home" XDG_RUNTIME_DIR="$root/run" \
    TMPDIR="$root/tmp" PIPEWIRE_RUNTIME_DIR="$root/run" PIPEWIRE_REMOTE=pipewire-0 \
    DBUS_SYSTEM_BUS_ADDRESS="unix:path=$root/absent" \
    dbus-run-session -- bash -eu -s -- "$root" "$1" <<'SESSION'
root=$1
trap 'kill $(jobs -p) 2>/dev/null || true; wait' EXIT
Xvfb -displayfd 3 -nolisten tcp 3>"$root/display" &
for _ in {1..100}; do [[ -s "$root/display" ]] && break; sleep .05; done
DISPLAY=:$(cat "$root/display")
export DISPLAY
xdpyinfo >/dev/null
pipewire >"$root/pipewire.log" 2>&1 &
sleep .4
# Policy only. Never enumerate hardware.
wireplumber -p policy >"$root/policy.log" 2>&1 &
policy=$!
if [[ "$2" == reconnect ]]; then
    mkfifo "$root/restart"
    (
        read -r _ <"$root/restart"
        kill "$policy"
        sleep .5
        exec wireplumber -p policy >>"$root/policy.log" 2>&1
    ) &
fi
sleep .6
for name in mockmic backup; do
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$name
        media.class=Audio/Source/Virtual object.linger=true audio.position=[ MONO ]
        adapter.auto-port-config={ mode=dsp monitor=true position=preserve } }"
    sleep .2
done
wpctl set-default "$(pw-dump | jq -r '.[]|select(.info.props["node.name"]=="mockmic")|.id')"
pw-record --raw --target mockmic --channels 1 --rate 48000 --format s16 -P '{ node.name=receiver }' - 2>"$root/receiver.log" | python3 -u -c '
import array, sys
while block := sys.stdin.buffer.read(48000):
    print(max(map(abs, array.array("h", block))))
' >"$root/levels" &
python3 -c '
import sys
try:
    import struct
    while True:
        for level in (1000, 6000):
            sys.stdout.buffer.write(struct.pack("=hh", level, -level) * 24000)
except BrokenPipeError:
    pass' | pw-cat --raw -p --target 0 --channels 1 --rate 48000 --format s16 -P '{ node.name=generator }' - 2>"$root/generator.log" &
sleep .6
pw-link generator:output_MONO mockmic:input_MONO
sleep 2
python3 -B tests/mock_mic.py "$root" "$2"
SESSION
