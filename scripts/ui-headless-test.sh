#!/usr/bin/env bash
# vindauga -- run the GTK integration tests in a throwaway headless Sway
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>
#
# This starts Sway on its headless backend with two virtual outputs, then runs
# the feature-gated `ui` test binary against the real Wayland socket.  It never
# uses the session that launched it:
#
#   nix shell nixpkgs#sway -c scripts/ui-headless-test.sh
#
# The test binary opens a real GTK window, drives Apply/Keep/Revert and a close,
# and checks Identify's layer-shell and fullscreen-fallback paths.
set -euo pipefail
unset CDPATH

cd "$(dirname "${BASH_SOURCE[0]}")/.."

for command in sway swaymsg; do
  if ! command -v "$command" >/dev/null 2>&1; then
    echo "missing $command; see the Nix invocation at the top of this script" >&2
    exit 2
  fi
done

root=$(mktemp -d /tmp/vindauga-ui-test.XXXXXX)
chmod 700 "$root"
sway_pid=
cleanup() {
  if [[ -n ${sway_pid:-} ]]; then
    kill "$sway_pid" 2>/dev/null || true
    wait "$sway_pid" 2>/dev/null || true
  fi

  rm -rf "$root"
}
trap cleanup EXIT

cat >"$root/sway.conf" <<'EOF'
output HEADLESS-1 resolution 1280x720 position 0 0
EOF

export XDG_RUNTIME_DIR="$root"
export XDG_CONFIG_HOME="$root/config"
export XDG_STATE_HOME="$root/state"
export XDG_CACHE_HOME="$root/cache"
export HOME="$root/home"
export XDG_CURRENT_DESKTOP=sway
export XDG_SESSION_TYPE=wayland
export WLR_BACKENDS=headless
export WLR_RENDERER=pixman
export WLR_LIBINPUT_NO_DEVICES=1
export SWAYSOCK="$root/sway.sock"
export GDK_BACKEND=wayland
export GSK_RENDERER=cairo
export NO_AT_BRIDGE=1
export GTK_A11Y=none
export VINDAUGA_UI_TEST=1
export VINDAUGA_UI_TEST_ROOT="$root"

mkdir -p "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$HOME"

sway --unsupported-gpu -c "$root/sway.conf" -d >"$root/sway.log" 2>&1 &
sway_pid=$!

for _ in $(seq 1 100); do
  [[ -S $SWAYSOCK ]] && break
  sleep 0.1
done

if [[ ! -S $SWAYSOCK ]]; then
  echo "sway did not start:" >&2
  tail -40 "$root/sway.log" >&2
  exit 1
fi

wayland_socket=$(find "$root" -maxdepth 1 -name 'wayland-*' -type s | head -n 1)

if [[ -z $wayland_socket ]]; then
  echo "sway did not create a Wayland socket:" >&2
  tail -40 "$root/sway.log" >&2
  exit 1
fi

export WAYLAND_DISPLAY
WAYLAND_DISPLAY=$(basename "$wayland_socket")

swaymsg -s "$SWAYSOCK" create_output >/dev/null

for _ in $(seq 1 100); do
  count=$(swaymsg -s "$SWAYSOCK" -t get_outputs 2>/dev/null |
    grep -c '"name"') || true

  [[ $count -ge 2 ]] && break
  sleep 0.1
done

if [[ ${count:-0} -lt 2 ]]; then
  echo "Sway did not finish creating the second headless output:" >&2
  swaymsg -s "$SWAYSOCK" -t get_outputs >&2
  exit 1
fi

if command -v dbus-run-session >/dev/null 2>&1; then
  dbus-run-session -- cargo test --locked --features ui-tests --test ui
else
  cargo test --locked --features ui-tests --test ui
fi
