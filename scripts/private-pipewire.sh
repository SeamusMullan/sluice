#!/usr/bin/env bash
# Runs a command against a PipeWire session of its own, with fake devices.
#
#   scripts/private-pipewire.sh cargo run --release
#
# Nothing here can reach the sound you are listening to. The session has its own
# runtime, config and state folders and its own D-Bus, and its session manager
# does not look for sound cards. Two null sinks, `device-a` and `device-b`, stand
# in for hardware. Everything is stopped and deleted when the command ends.
#
# The engine's tests start one of these each. Inside, SLUICE_PRIVATE_SESSION
# names the session's folder.
set -euo pipefail

if [ $# -eq 0 ]; then
    echo "usage: $0 <command> [arguments...]" >&2
    exit 2
fi

# A Unix socket's path may only be about 100 bytes long, so keep this short.
root=$(mktemp -d "${SLUICE_PRIVATE_PARENT:-/tmp}/sluice-pw.XXXXXX")
pids=()
finish() {
    status=$?
    trap - EXIT INT TERM
    for ((i = ${#pids[@]} - 1; i >= 0; i--)); do
        kill "${pids[$i]}" 2>/dev/null || true
    done
    for pid in "${pids[@]}"; do
        wait "$pid" 2>/dev/null || true
    done
    if [ -n "${SLUICE_KEEP_LOGS:-}" ]; then
        mkdir -p "$SLUICE_KEEP_LOGS"
        \cp -f "$root"/*.log "$SLUICE_KEEP_LOGS"/ 2>/dev/null || true
    fi
    rm -rf "$root"
    exit "$status"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -m 700 "$root"/{run,config,state,data,cache}
mkdir -p "$root"/config/{pipewire,wireplumber/wireplumber.conf.d,wireplumber/main.lua.d,wireplumber/bluetooth.lua.d}

# Forget everything that points at the real session.
unset PIPEWIRE_REMOTE PIPEWIRE_CORE PIPEWIRE_LATENCY PIPEWIRE_QUANTUM PIPEWIRE_RATE \
    PIPEWIRE_PROPS PIPEWIRE_NODE PIPEWIRE_ALSA PIPEWIRE_CONFIG_NAME PULSE_SERVER \
    PULSE_RUNTIME_PATH DBUS_SESSION_BUS_ADDRESS WIREPLUMBER_CONFIG_DIR \
    WIREPLUMBER_DATA_DIR
export XDG_RUNTIME_DIR="$root/run" PIPEWIRE_RUNTIME_DIR="$root/run"
export XDG_CONFIG_HOME="$root/config" XDG_STATE_HOME="$root/state"
export XDG_DATA_HOME="$root/data" XDG_CACHE_HOME="$root/cache"
export SLUICE_PRIVATE_SESSION="$root"

# A complete server configuration, so none from this machine is read.
cat >"$root/config/pipewire/pipewire.conf" <<'CONF'
context.properties = {
    core.daemon = true
    core.name   = pipewire-0
    default.clock.rate          = 48000
    default.clock.allowed-rates = [ 44100 48000 96000 ]
    default.clock.quantum       = 64
    default.clock.min-quantum   = 32
    default.clock.max-quantum   = 8192
    settings.check-quantum      = false
    settings.check-rate         = false
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-rt
      args = { nice.level = -11 }
      flags = [ ifexists nofail ] }
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-profiler }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-session-manager }
]
context.objects = [
    { factory = spa-node-factory
      args = { factory.name = support.node.driver
               node.name = Dummy-Driver
               node.group = pipewire.dummy
               priority.driver = 20000 } }
    { factory = adapter
      args = { factory.name = support.null-audio-sink
               node.name = device-a
               node.description = "Device A"
               media.class = Audio/Sink
               audio.position = [ FL FR ]
               priority.session = 1000
               priority.driver = 30000
               object.linger = true } }
    { factory = adapter
      args = { factory.name = support.null-audio-sink
               node.name = device-b
               node.description = "Device B"
               media.class = Audio/Sink
               audio.position = [ FL FR ]
               priority.session = 900
               priority.driver = 29000
               object.linger = true } }
]
CONF

# WirePlumber 0.5 and later.
cat >"$root/config/wireplumber/wireplumber.conf.d/no-hardware.conf" <<'CONF'
wireplumber.profiles = {
  main = {
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
    support.portal-permissionstore = disabled
    support.reserve-device = disabled
    support.logind = disabled
  }
}
CONF
# WirePlumber 0.4.
echo 'alsa_monitor.enabled = false
v4l2_monitor.enabled = false
libcamera_monitor.enabled = false' >"$root/config/wireplumber/main.lua.d/90-no-hardware.lua"
echo 'bluez_monitor.enabled = false
bluez_midi_monitor.enabled = false' >"$root/config/wireplumber/bluetooth.lua.d/90-no-hardware.lua"

dbus-daemon --session --nofork --nopidfile --address="unix:path=$root/run/bus" \
    >"$root/dbus.log" 2>&1 &
pids+=($!)
export DBUS_SESSION_BUS_ADDRESS="unix:path=$root/run/bus"

wait_for() {
    for _ in $(seq 100); do
        if "${@:2}" >/dev/null 2>&1; then return; fi
        sleep 0.1
    done
    echo "$0: $1 did not start" >&2
    tail -n 40 "$root"/*.log >&2
    exit 1
}
wait_for D-Bus test -S "$root/run/bus"
start_pipewire() {
    # No display: the server must not hook the real desktop's bell.
    env -u DISPLAY -u WAYLAND_DISPLAY PIPEWIRE_CONFIG_DIR="$root/config/pipewire" \
        pipewire >"$root/pipewire.log" 2>&1 &
    pids+=($!)
    echo $! >"$root/pipewire.pid"
}
start_wireplumber() {
    env -u DISPLAY -u WAYLAND_DISPLAY wireplumber >"$root/wireplumber.log" 2>&1 &
    pids+=($!)
    echo $! >"$root/wireplumber.pid"
}
default_is_chosen() { pw-metadata -n default 0 default.audio.sink | grep -q device-a; }
start_pipewire
wait_for PipeWire test -S "$root/run/pipewire-0"
start_wireplumber
wait_for WirePlumber default_is_chosen

# Without this, bash gives a background command no input. Tests keep a session
# open for as long as they hold on to its input.
"$@" <&0 &
command=$!
pids+=("$command")
wait "$command"
