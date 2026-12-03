#!/usr/bin/env bash
# vindauga -- exercise the wlr-output-management backend in a throwaway Sway
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>
#
# Sway is started with its headless backend on a private runtime directory, so
# this never touches the session that is running it.  The script needs sway,
# swaymsg and jq; on Nix:
#
#   nix shell nixpkgs#sway nixpkgs#jq -c scripts/wlr-headless-test.sh
#
# VINDAUGA_BIN can point at another build (the default is target/debug/vindauga).
set -euo pipefail
unset CDPATH

cd "$(dirname "${BASH_SOURCE[0]}")/.."

bin=${VINDAUGA_BIN:-$PWD/target/debug/vindauga}

for command in sway swaymsg jq; do
  if ! command -v "$command" >/dev/null 2>&1; then
    echo "missing $command; see the Nix invocation at the top of this script" >&2
    exit 2
  fi
done

if [[ ! -x $bin ]]; then
  echo "no vindauga binary at $bin; run cargo build first or set VINDAUGA_BIN" >&2
  exit 2
fi

root=$(mktemp -d /tmp/vindauga-wlr-test.XXXXXX)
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
export XDG_CURRENT_DESKTOP=sway
export WLR_BACKENDS=headless
export WLR_RENDERER=pixman
export WLR_LIBINPUT_NO_DEVICES=1
export SWAYSOCK="$root/sway.sock"

mkdir -p "$XDG_CONFIG_HOME" "$XDG_STATE_HOME"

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

if [[ $(swaymsg -s "$SWAYSOCK" -t get_outputs | jq 'length') -ne 2 ]]; then
  echo "Sway did not create the second headless output:" >&2
  swaymsg -s "$SWAYSOCK" -t get_outputs >&2
  exit 1
fi

cat >"$root/settings.scm" <<'EOF'
(use-modules (vindauga config))
(vindauga!
 #:confirm-seconds 0
 #:profiles
 (list
  (profile "stack"
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1)
   (output "HEADLESS-2" #:enabled? #t #:mode "1920x1080" #:position '(0 . 720) #:scale 1))
  (profile "off"
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1)
   (output "HEADLESS-2" #:enabled? #f))
  (profile "auto"
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1)
   (output "HEADLESS-2" #:enabled? #t #:mode 'auto #:position '(0 . 720) #:scale 1))
  (profile "both"
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1)
   (output "HEADLESS-2" #:enabled? #t #:mode "1920x1080" #:position '(0 . 720) #:scale 1))
  (profile "scaled"
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 2)
   (output "HEADLESS-2" #:enabled? #t #:mode "1920x1080" #:position '(640 . 0) #:scale 1))
  (profile "unsupported"
   (output "HEADLESS-1" #:enabled? #t #:mode "3840x2160" #:position '(0 . 0) #:scale 1)
   (output "HEADLESS-2" #:enabled? #f))
  (profile "rotated"
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1 #:transform '90)
   (output "HEADLESS-2" #:enabled? #t #:mode "1920x1080" #:position '(720 . 0) #:scale 1))))
EOF

apply() {
  "$bin" --backend wlr --config "$root/settings.scm" apply "$1" >/dev/null
}

sway_output() {
  swaymsg -s "$SWAYSOCK" -t get_outputs |
    jq --arg name "$1" '.[] | select(.name == $name)'
}

vindauga_output() {
  "$bin" --backend wlr list --json |
    jq --arg name "$1" '.[] | select(.connector == $name)'
}

expect_sway() {
  local name=$1 expression=$2

  if ! sway_output "$name" | jq -e "$expression" >/dev/null; then
    echo "Sway $name did not satisfy: $expression" >&2
    sway_output "$name" >&2
    exit 1
  fi
}

expect_vindauga() {
  local name=$1 expression=$2

  if ! vindauga_output "$name" | jq -e "$expression" >/dev/null; then
    echo "vindauga $name did not satisfy: $expression" >&2
    vindauga_output "$name" >&2
    exit 1
  fi
}

echo "list and dump"
"$bin" --backend wlr list --json | jq -e 'length == 2' >/dev/null
"$bin" --backend wlr dump --json --name headless | jq -e '.displays | length == 2' >/dev/null

echo "move"
apply stack
expect_sway HEADLESS-2 '.rect.x == 0 and .rect.y == 720'
expect_vindauga HEADLESS-2 '.enabled and .position == [0, 720]'

echo "disable"
apply off
expect_sway HEADLESS-2 '.active == false'
expect_vindauga HEADLESS-2 '.enabled == false'

echo "auto cannot invent a mode for a disabled head"
if apply auto; then
  echo "auto re-enabled a head with no advertised modes" >&2
  exit 1
fi

echo "fixed mode re-enables it"
apply both
expect_sway HEADLESS-2 '.active and .rect.y == 720'
expect_vindauga HEADLESS-2 '.enabled and .current.width == 1920'

echo "scale"
apply scaled
expect_sway HEADLESS-1 '.scale == 2 and .rect.width == 640'
expect_sway HEADLESS-2 '.rect.x == 640'
expect_vindauga HEADLESS-1 '.scale == 2 and .position == [0, 0]'

echo "unsupported mode is refused before anything is saved"
rm -f "$XDG_STATE_HOME/vindauga/layout.json"
if apply unsupported; then
  echo "an unavailable 4K mode was accepted" >&2
  exit 1
fi

if [[ -e $XDG_STATE_HOME/vindauga/layout.json ]]; then
  echo "a refused arrangement was saved" >&2
  exit 1
fi

expect_sway HEADLESS-1 '.scale == 2 and .rect.width == 640'

echo "rotate"
apply rotated
expect_sway HEADLESS-1 '.rect.width == 720 and .rect.height == 1280'
expect_sway HEADLESS-2 '.rect.x == 720'
expect_vindauga HEADLESS-1 '.transform == "rotate90"'

echo "wlr headless check passed"
