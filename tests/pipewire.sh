#!/usr/bin/env bash
# Run after cargo build. The isolated daemon has no session manager or hardware nodes.
set -euo pipefail
XDG_RUNTIME_DIR=$(mktemp -d)
export XDG_RUNTIME_DIR
# A separate socket still lets PipeWire load the user's node and startup rules.
export HOME="$XDG_RUNTIME_DIR" XDG_CONFIG_HOME="$XDG_RUNTIME_DIR/config"
unset PIPEWIRE_CONFIG_DIR PIPEWIRE_CONFIG_NAME PIPEWIRE_CONFIG_PREFIX
export PIPEWIRE_RUNTIME_DIR=$XDG_RUNTIME_DIR PIPEWIRE_REMOTE=pipewire-0
# Provide the default metadata store normally created by a session manager.
config="$XDG_CONFIG_HOME/pipewire/pipewire.conf.d"
mkdir -p "$config"
echo 'context.objects = [ { factory = metadata args = { metadata.name = default } } ]' > "$config/default.conf"
pipewire >"$XDG_RUNTIME_DIR/log" 2>&1 &
server=$!
cleanup() { kill "$server" 2>/dev/null || true; wait "$server" || true; rm -rf -- "$XDG_RUNTIME_DIR"; }
trap cleanup EXIT
sleep .3
node(){ pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 media.class=$2 object.linger=true audio.position=[ MONO ] adapter.auto-port-config={ mode=dsp monitor=true position=preserve } }"; }
node mic Audio/Source/Virtual
node app Audio/Sink
sleep .2
node second Audio/Source/Virtual
bin=${CARGO_TARGET_DIR:-target}/debug/naberius
out="$XDG_RUNTIME_DIR/cuts"
pw-link mic:capture_MONO app:playback_MONO
# Keep the default distinct from the app's link after the switch.
pw-metadata 0 default.audio.source '{"name":"mic"}' Spa:String:JSON
check_default() {
  local snapshot default_serial expected=${2:-mic}
  snapshot=$("$bin" doctor --target "serial:$app_serial" --json)
  [[ $snapshot == *'"node":"app"'* && $snapshot =~ '"to":'([0-9]+) ]]
  [[ ${BASH_REMATCH[1]} == "$app_serial" ]]
  [[ $snapshot == *'"default_input":"'"$expected"'"'* ]] || { echo "Unexpected default input" >&2; return 1; }
  [[ $snapshot =~ '"default_input_serial":'([0-9]+) ]]
  default_serial=${BASH_REMATCH[1]}
  [[ $snapshot =~ '"from":'([0-9]+) ]]
  if [[ $1 == linked ]]; then
    [[ ${BASH_REMATCH[1]} == "$default_serial" ]]
  else
    [[ ${BASH_REMATCH[1]} != "$default_serial" ]]
  fi
}
# Use the live serial from doctor for the documented capture workflow.
snapshot=$("$bin" doctor --target app --json)
[[ $snapshot =~ '"serial":'([0-9]+) ]]
app_serial=${BASH_REMATCH[1]}
check_default linked
"$bin" diagnose --target "serial:$app_serial" --after 1s --out "$out" 2>"$XDG_RUNTIME_DIR/completed-progress" &
pid=$!
for i in {1..100};do test -d "$out" && break; sleep .05;done
test -d "$out"
pw-link -d mic:capture_MONO app:playback_MONO
sleep .1
"$bin" mark --event dropout
pw-link second:capture_MONO app:playback_MONO
# A mark directory appears atomically once the whole window has been saved.
for i in {1..100}; do test -d "$out/1" && break; sleep .05; done
test -d "$out/1"
kill -INT "$pid"
status=0
wait "$pid" || status=$?
test "$status" = 130
diff -u <(echo 'Saved mark 1') <(grep '^Saved mark ' "$XDG_RUNTIME_DIR/completed-progress")
grep -Fxq 'interrupted; saved marks [1]' "$XDG_RUNTIME_DIR/completed-progress"
"$bin" report "$out/1" --redact --out "$out/test.zip"
manifest=$(unzip -p "$out/test.zip" manifest.json)
[[ $manifest == *'"stop":"complete"'* ]]
report=$(unzip -p "$out/test.zip" report.md)
unzip -p "$out/test.zip" timeline.csv | awk -F, -v report="$report" '
  $2=="node" { role[$3]=$12 }
  $2=="default" {
    defaults++
    if ($6=="snapshot" && $4=="" && $1<0) initial=$5
  }
  $2=="link" && $6=="remove" && $1<0 { src=$4; dst=$5; removed=$1 }
  $2=="mark" && $1==0 { marked=1 }
  $2=="link" && $6=="add" && $1>0 && $5==dst && $4!=src { switched=1; nextsrc=$4; added=$1 }
  END {
    note="The link from " src " to " dst " was removed at " removed " ms. A link from " nextsrc " to " dst " was then added at " added " ms."
    # Switching the link must not produce a default input change.
    exit !(defaults==1 && initial!="" && initial==src && marked && switched &&
           role[dst]=="target" && role[src]=="upstream" && role[nextsrc]=="upstream" &&
           index(report, note))
  }'
test ! -e "$XDG_RUNTIME_DIR/naberius/$pid.sock"
# Keep the switched link intact across a forced exit and a fresh session.
links=$(pw-link -lI)
[[ $links == *second:capture_MONO* && $links == *app:playback_MONO* ]]
nodes=$(pw-cli ls Node)
[[ $nodes == *'node.name = "app"'* ]]
mute_state() {
  pw-cli enum-params "$1" Props | awk '/Props:mute / { getline; if ($1 == "Bool") print $2 }'
}
volume_state() {
  LC_ALL=C pw-cli enum-params "$1" Props | awk '
    /Props:volume / { getline; if ($1 == "Float") vol=$2 }
    /Props:channelVolumes / { getline; getline; if ($1 == "Float") ch=$2 }
    END { if (vol != "" && ch != "") print vol, ch }
  '
}
pw-cli set-param second Props '{ mute: true, volume: 0.75, channelVolumes: [ 0.5 ] }' >/dev/null
for i in {1..100}; do
  [[ $(mute_state second) == true && $(volume_state second) == "0.750000 0.500000" ]] && break
  sleep .05
done
check_audio_state() {
  check_default switched
  local current
  current=$(pw-link -lI)
  [[ $current == "$links" ]] || { echo "PipeWire links changed during monitoring" >&2; return 1; }
  [[ $(mute_state second) == true && $(mute_state mic) == false ]] || {
    echo "Unexpected virtual input mute state" >&2
    return 1
  }
  [[ $(volume_state second) == "0.750000 0.500000" && $(volume_state mic) == "1.000000 1.000000" ]] || {
    echo "Unexpected virtual input volume" >&2
    return 1
  }
}
check_audio_state
"$bin" diagnose --target app --out "$out/killed" &
pid=$!
for i in {1..100}; do test -d "$out/killed" && break; sleep .05; done
test -d "$out/killed"
check_audio_state
kill -KILL "$pid"
status=0
wait "$pid" 2>/dev/null || status=$?
test "$status" = 137
stale=$pid
snapshot=$("$bin" doctor --json)
[[ $snapshot == *'"refused_session_ids":['"$pid"']'* ]]
status=0
reply=$("$bin" mark --event dropout --json 2>"$out/refused") || status=$?
test "$status" = 4
[[ $reply == *'"error":'*'refused the connection'*'naberius diagnose'*'Ready, session'* ]]
[[ $reply != *'"result":'* && $reply != *'"available_session_ids":'* ]]
test -S "$XDG_RUNTIME_DIR/naberius/$pid.sock"
check_audio_state

"$bin" diagnose --target app --out "$out/empty" 2>"$out/empty-progress" &
pid=$!
for i in {1..100};do test -d "$out/empty" && break; sleep .05;done
test -d "$out/empty"
status=0
reply=$("$bin" mark --event dropout --session "$stale" --json 2>"$out/stale") || status=$?
test "$status" = 4
[[ $reply == *"Session $stale refused the connection"*"No mark was sent"* ]]
[[ $reply != *'"result":'* ]]
test -S "$XDG_RUNTIME_DIR/naberius/$stale.sock"
kill -INT "$pid"
status=0
wait "$pid" || status=$?
test "$status" = 130
test -z "$(ls -A "$out/empty")"
grep -Fq 'No marks were saved. The in-memory history was discarded.' "$out/empty-progress"
check_audio_state

# Interrupt four overlapping windows while they are still collecting events.
export LC_ALL=C
overlap="$out/overlap"
"$bin" diagnose --target app --after 60s --out "$overlap" --json >"$out/overlap.json" 2>"$out/progress" &
pid=$!
for i in {1..100}; do test -d "$overlap" && break; sleep .05; done
test -d "$overlap"
# Automatic selection must skip the stale socket from the killed session.
"$bin" mark --event dropout
# A failed stdout write must not hide an accepted mark or prompt a duplicate.
for id in 2 3; do
  flags=()
  if (( id == 3 )); then flags=(--json); fi
  status=0
  "$bin" mark --event dropout --session "$pid" "${flags[@]}" >/dev/full 2>"$out/write-error" || status=$?
  test "$status" = 1
  error=$(<"$out/write-error")
  [[ $error == *"Accepted mark $id."*"Saved mark $id"*'Do not repeat this mark.'* ]]
  [[ $error == *"Could not write to stdout"* ]]
done
"$bin" mark --event dropout --session "$pid"
status=0
"$bin" mark --event dropout --session "$pid" 2>"$out/rejection" || status=$?
test "$status" = 4
rejection=$(<"$out/rejection")
[[ $rejection == *'Mark rejected'*'four windows already open'*'not queued'* ]]
[[ $rejection == *'Saved mark'*'new timestamp'* ]]
status=0
reply=$("$bin" mark --event dropout --session "$pid" --json 2>"$out/json-rejection") || status=$?
test "$status" = 4
[[ $reply == *'"schema_version":1'* && $reply == *'"error":"Mark rejected:'*'four windows already open'*'not queued'* ]]
[[ $reply != *'"result":'* ]]
kill -INT "$pid"
status=0
wait "$pid" || status=$?
test "$status" = 130
grep -Fq '"saved_mark_ids":[1,2,3,4]' "$out/overlap.json"
progress=$(<"$out/progress")
[[ $progress == "Ready, session $pid"$'\n'*"naberius mark --event dropout --session $pid"$'\n'* ]]
# Each accepted mark gets one save notice, and rejected requests get none.
diff -u <(printf 'Saved mark %s\n' {1..4}) <(grep '^Saved mark ' "$out/progress" | sort)
test ! -e "$overlap/5"
for id in {1..4}; do
  "$bin" report "$overlap/$id" --redact --out "$out/$id.zip"
  manifest=$(unzip -p "$out/$id.zip" manifest.json)
  [[ $manifest == *'"stop":"interrupted"'* ]]
  report=$(unzip -p "$out/$id.zip" report.md)
  [[ $report == *'Partial window.'* && $report == *'Monitoring was interrupted.'* ]]
  unzip -p "$out/$id.zip" timeline.csv | awk -F, -v id="$id" -v report="$report" '
    $2=="mark" {
      count++
      if ($1 == "" || $6 != "dropout") bad=1
      if (count < id && $1 >= 0) bad=1
      if (count == id && ($1 != 0 || !index(report, "mark " id " of 4 in timeline.csv (line " NR ")."))) bad=1
      if (count > id && $1 <= 0) bad=1
    }
    END { exit (bad || count != 4) }'
done
check_audio_state

# With two live monitors, probing the sockets must not mark either session.
"$bin" diagnose --target app --out "$out/first" --json >"$out/first.json" &
first=$!
"$bin" diagnose --target app --before 15s --after 0s --out "$out/second" --json >"$out/second.json" &
second=$!
for i in {1..100}; do
  [[ -d $out/first && -d $out/second ]] && break
  sleep .05
done
[[ -d $out/first && -d $out/second ]]
status=0
"$bin" mark --event dropout 2>"$out/ambiguous" || status=$?
test "$status" = 4
ids="$first, $second"
if (( first > second )); then ids="$second, $first"; fi
[[ $(<"$out/ambiguous") == *"No mark was sent"*"--session (available IDs: $ids)" ]]
window='"requested_ns":[-15000000000,0]'
for id in 1 2; do
  reply=$("$bin" mark --event dropout --session "$second" --json)
  [[ $reply =~ '"mark_id":'"$id"[,}] && $reply == *"$window"* ]]
  path="$out/second/$id/manifest.json"
  for i in {1..100}; do test -f "$path" && break; sleep .05; done
  manifest=$(<"$path")
  [[ $manifest =~ '"mark_id":'"$id"[,}] ]]
  [[ $manifest == *"$window"* && $manifest == *'"stop":"complete"'* ]]
  [[ $manifest =~ '"actual_ns":['-?[0-9]+',0]' ]]
done
kill -INT "$first" "$second"
for pid in "$first" "$second"; do
  status=0
  wait "$pid" || status=$?
  test "$status" = 130
done
grep -Fq '"saved_mark_ids":[]' "$out/first.json"
test -z "$(ls -A "$out/first")"
grep -Fq '"saved_mark_ids":[1,2]' "$out/second.json"
test ! -e "$out/second/3"
check_audio_state

# A default change must not look like a change to the app's existing link.
"$bin" diagnose --target app --after 1s --out "$out/default" &
pid=$!
for i in {1..100}; do test -d "$out/default" && break; sleep .05; done
test -d "$out/default"
"$bin" mark --event dropout --session "$pid"
pw-metadata 0 default.audio.source '{"name":"second"}' Spa:String:JSON
for i in {1..100}; do test -d "$out/default/1" && break; sleep .05; done
test -d "$out/default/1"
check_default linked second
kill -INT "$pid"
status=0
wait "$pid" || status=$?
test "$status" = 130
check_default linked second
pw-metadata 0 default.audio.source '{"name":"mic"}' Spa:String:JSON
check_audio_state
"$bin" report "$out/default/1" --redact --out "$out/default.zip"
report=$(unzip -p "$out/default.zip" report.md)
unzip -p "$out/default.zip" timeline.csv | awk -F, -v report="$report" '
  $2=="default" && $6=="snapshot" { original=$5 }
  $2=="link" && $6=="snapshot" { connected=$4 }
  $2=="link" && ($6=="add" || $6=="remove") { rewired=1 }
  $2=="default" && $6=="change" && $1>0 { changes++; previous=$4; current=$5; change_time=$1; change_line=NR }
  END {
    exit !(original!="" && connected!="" && original!=connected && !rewired &&
           changes==1 && previous==original && current==connected &&
           index(report, "The default input reference changed from " previous " to " current ".") &&
           index(report, "The recorded update nearest the mark was at " change_time " ms on line " change_line " of timeline.csv."))
  }'

# Compare notification times in the shared ZIP, independent of scheduling delays.
before_reconnect=$(pw-link -l)
"$bin" diagnose --target app --after 1s --out "$out/reconnect" &
pid=$!
for i in {1..100}; do test -d "$out/reconnect" && break; sleep .05; done
test -d "$out/reconnect"
[[ $(mute_state mic) == false && $(volume_state mic) == "1.000000 1.000000" ]]
pw-cli set-param mic Props '{ mute: true, volume: 0.5, channelVolumes: [ 0.25 ] }' >/dev/null
for i in {1..100}; do
  [[ $(mute_state mic) == true && $(volume_state mic) == "0.500000 0.250000" ]] && break
  sleep .05
done
[[ $(mute_state mic) == true && $(volume_state mic) == "0.500000 0.250000" ]]
pw-link -d second:capture_MONO app:playback_MONO
"$bin" mark --event dropout --session "$pid"
pw-link second:capture_MONO app:playback_MONO
for i in {1..100}; do test -d "$out/reconnect/1" && break; sleep .05; done
test -d "$out/reconnect/1"
# No session manager links new streams here, so a recording stream would only show up as a node.
[[ $(pw-cli ls Node) == "$nodes" ]] || { echo "PipeWire nodes changed during monitoring" >&2; exit 1; }
[[ $(mute_state mic) == true ]] || { echo "Default input unexpectedly unmuted" >&2; exit 1; }
[[ $(volume_state mic) == "0.500000 0.250000" && $(volume_state second) == "0.750000 0.500000" ]] || {
  echo "Unexpected virtual input volume" >&2
  exit 1
}
kill -INT "$pid"
status=0
wait "$pid" || status=$?
test "$status" = 130
[[ $(mute_state mic) == true ]] || { echo "Default input unexpectedly unmuted" >&2; exit 1; }
[[ $(volume_state mic) == "0.500000 0.250000" && $(volume_state second) == "0.750000 0.500000" ]] || {
  echo "Unexpected virtual input volume" >&2
  exit 1
}
# Recreating the link may give it a new registry ID.
[[ $(pw-link -l) == "$before_reconnect" ]]
check_default switched
"$bin" report "$out/reconnect/1" --redact --out "$out/reconnect.zip"
report=$(unzip -p "$out/reconnect.zip" report.md)
[[ $report == *'This measures notification timing only.'* ]]
unzip -p "$out/reconnect.zip" timeline.csv | awk -F, -v report="$report" '
  $2=="link" && $6=="remove" { start=$1; src=$4; dst=$5 }
  $2=="link" && $6=="add" && $4==src && $5==dst { finish=$1 }
  END {
    note="For links from " src " to " dst ", the observed interval between removal and addition was "
    split(report, parts, note)
    elapsed=parts[2]+0
    exit !(src!="" && dst!="" && finish>start && elapsed>0 &&
           sprintf("%.6f", elapsed) == sprintf("%.6f", finish-start) &&
           index(report, "from " start " ms to " finish " ms."))
  }'

# Recreate the app's source, as when a microphone is unplugged and plugged back in.
"$bin" diagnose --target app --after 3s --out "$out/replug" &
pid=$!
for i in {1..100}; do test -d "$out/replug" && break; sleep .05; done
test -d "$out/replug"
"$bin" mark --event dropout --session "$pid"
pw-cli destroy second
for i in {1..100}; do
  [[ $(pw-link -o) == *second:capture_MONO* ]] || break
  sleep .05
done
node second Audio/Source/Virtual
for i in {1..100}; do
  [[ $(pw-link -o) == *second:capture_MONO* ]] && break
  sleep .05
done
pw-link second:capture_MONO app:playback_MONO
for i in {1..100}; do test -d "$out/replug/1" && break; sleep .05; done
test -d "$out/replug/1"
kill -INT "$pid"
status=0
wait "$pid" || status=$?
test "$status" = 130
"$bin" report "$out/replug/1" --redact --out "$out/replug.zip"
report=$(unzip -p "$out/replug.zip" report.md)
unzip -p "$out/replug.zip" timeline.csv | awk -F, -v report="$report" '
  $2=="node" && $6=="remove" { unplugged=$3 }
  $2=="node" && $6=="add" { plugged=$3 }
  $2=="link" && $6=="remove" { src=$4; dst=$5; removed=$1 }
  $2=="link" && $6=="add" { nextsrc=$4; added=$1 }
  END {
    note="The link from " src " to " dst " was removed at " removed " ms. A link from " nextsrc " to " dst " was then added at " added " ms."
    exit !(src!="" && src==unplugged && nextsrc!="" && nextsrc==plugged && index(report, note))
  }' || { echo "Unplugged source missing from the report" >&2; exit 1; }
