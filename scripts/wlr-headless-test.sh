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
   (output "HEADLESS-2" #:enabled? #t #:mode "1920x1080" #:position '(720 . 0) #:scale 1))
  ;; HEADLESS-3 is created later in this script.  This rule is required, so
  ;; applying while it is absent must refuse before turning HEADLESS-2 off.
  (profile "needs-third"
   #:disable-others? #t
   (output "HEADLESS-3" #:enabled? #t #:mode "1920x1080" #:position '(0 . 0) #:scale 1 #:required? #t)
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1))
  (profile "third-optional"
   #:disable-others? #t
   (output "HEADLESS-3" #:enabled? #t #:mode "1920x1080" #:position '(0 . 0) #:scale 1)
   (output "HEADLESS-1" #:enabled? #t #:mode 'auto #:position '(0 . 0) #:scale 1 #:transform 'normal))))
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

echo "a missing required dock blocks an owning profile"
required_layout=$XDG_STATE_HOME/vindauga/layout.json
cp "$required_layout" "$root/required-layout.before"
if "$bin" --backend wlr --config "$root/settings.scm" apply needs-third \
  >"$root/required.out" 2>"$root/required.err"; then
  echo "a profile with a missing required display was applied" >&2
  exit 1
fi

cmp -s "$root/required-layout.before" "$required_layout" || {
  echo "a refused required profile rewrote the saved arrangement" >&2
  exit 1
}

grep -q "required, not connected: HEADLESS-3" "$root/required.out" "$root/required.err" || {
  echo "the preflight did not name the missing required display:" >&2
  cat "$root/required.out" "$root/required.err" >&2
  exit 1
}

grep -q "was not applied" "$root/required.out" "$root/required.err" || {
  echo "the refused profile did not say it was not applied:" >&2
  cat "$root/required.out" "$root/required.err" >&2
  exit 1
}

# A required missing display must not have turned HEADLESS-2 off or changed
# the laptop's rotation and scale.
expect_sway HEADLESS-1 '.scale == 1 and .rect.width == 720 and .rect.height == 1280'
expect_sway HEADLESS-2 '.active == true and .rect.x == 720'

echo "a missing optional output still applies"
apply third-optional
expect_sway HEADLESS-1 '.active == true'
expect_sway HEADLESS-2 '.active == false'

# Put both displays back for the saved-layout tests below.
apply stack
expect_sway HEADLESS-2 '.active == true and .rect.y == 720'

echo "preflight names the changes"
"$bin" --backend wlr --config "$root/settings.scm" apply scaled --dry-run \
  >"$root/preflight.out" 2>"$root/preflight.err"
grep -q "preflight:" "$root/preflight.out" || {
  echo "apply did not print a preflight:" >&2
  cat "$root/preflight.out" "$root/preflight.err" >&2
  exit 1
}
grep -q "HEADLESS-1: scale 1 → 2" "$root/preflight.out" || {
  echo "the preflight did not name the changed display and scale:" >&2
  cat "$root/preflight.out" "$root/preflight.err" >&2
  exit 1
}

layout=$XDG_STATE_HOME/vindauga/layout.json

# A complete restore must not rewrite the file it was given.  HEADLESS-2 is
# connected but absent from the saved layout; the old restore used to save the
# applied layout again and make the next login wait for that transient head.
echo "restore leaves the saved arrangement unchanged"
cat >"$layout" <<'EOF'
{
  "backend": "wlr-output-management",
  "saved_at": 0,
  "layout": {
    "displays": {
      "HEADLESS-1": {"enabled": true, "mode": {"width": 1280, "height": 720, "refresh_mhz": 0, "preferred": false}, "scale": 1.0, "transform": "normal", "position": [0, 0], "vrr": "off"}
    }
  }
}
EOF
cp "$layout" "$root/layout.before"
"$bin" --backend wlr restore --if-present >/dev/null
expect_sway HEADLESS-1 '.active and .rect.width == 1280 and .rect.height == 720'
cmp -s "$root/layout.before" "$layout" || {
  echo "restore rewrote the saved arrangement" >&2
  exit 1
}

# Nothing in the saved file is on.  The session still gets a usable desk, but
# the command must not claim that it restored the arrangement.
echo "an unrestorable saved arrangement exits non-zero after a safe fallback"
cat >"$layout" <<'EOF'
{
  "backend": "wlr-output-management",
  "saved_at": 0,
  "layout": {
    "displays": {
      "HEADLESS-1": {"enabled": false, "mode": {"width": 1280, "height": 720, "refresh_mhz": 0, "preferred": false}, "scale": 1.0, "transform": "normal", "position": [0, 0], "vrr": "off"},
      "HEADLESS-2": {"enabled": false, "mode": {"width": 1920, "height": 1080, "refresh_mhz": 0, "preferred": false}, "scale": 1.0, "transform": "normal", "position": [1280, 0], "vrr": "off"}
    }
  }
}
EOF
cp "$layout" "$root/layout.before"
transaction=$XDG_STATE_HOME/vindauga/transaction.json
fallback_before=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$fallback_before" --argjson pending "$fallback_before" '
  {
    id: "live-restore-fallback",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 15,
    updated_at: 16,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
if "$bin" --backend wlr restore --if-present >"$root/restore.out" 2>"$root/restore.err"; then
  echo "restore reported success for an arrangement it could not restore" >&2
  exit 1
fi
grep -q "cannot be applied" "$root/restore.err" || {
  echo "restore did not explain the safe fallback:" >&2
  cat "$root/restore.err" >&2
  exit 1
}
if grep -q "Restored the arrangement" "$root/restore.out"; then
  echo "restore claimed it restored an unusable arrangement" >&2
  exit 1
fi
expect_sway HEADLESS-1 '.active == true'
expect_sway HEADLESS-2 '.active == true'
cmp -s "$root/layout.before" "$layout" || {
  echo "the fallback rewrote the saved arrangement" >&2
  exit 1
}
[[ -e $transaction ]] || {
  echo "a failed restore fallback deleted the pending transaction" >&2
  exit 1
}
rm -f "$transaction"

# A named profile restore applies the profile but, like restoring layout.json,
# must not replace the arrangement the next login reads.
echo "a profile restore leaves the saved arrangement unchanged"
cp "$layout" "$root/layout.before"
"$bin" --backend wlr --config "$root/settings.scm" restore stack \
  >"$root/profile.out" 2>"$root/profile.err"
grep -q "Applied profile" "$root/profile.out" || {
  echo "the profile was not applied:" >&2
  cat "$root/profile.out" "$root/profile.err" >&2
  exit 1
}
cmp -s "$root/layout.before" "$layout" || {
  echo "a profile restore rewrote the saved arrangement" >&2
  exit 1
}

# The login path must wait for a dock that enumerates after restore starts.
echo "restore waits for a display that enumerates late"
cat >"$layout" <<'EOF'
{
  "backend": "wlr-output-management",
  "saved_at": 0,
  "layout": {
    "displays": {
      "HEADLESS-1": {"enabled": true, "mode": {"width": 1280, "height": 720, "refresh_mhz": 0, "preferred": false}, "scale": 1.0, "transform": "normal", "position": [0, 0], "vrr": "off"},
      "HEADLESS-3": {"enabled": true, "mode": {"width": 1920, "height": 1080, "refresh_mhz": 0, "preferred": false}, "scale": 1.0, "transform": "normal", "position": [1280, 0], "vrr": "off"}
    }
  }
}
EOF
cp "$layout" "$root/layout.before"
"$bin" --backend wlr restore --if-present >"$root/late.out" 2>"$root/late.err" &
restore_pid=$!
sleep 1
swaymsg -s "$SWAYSOCK" create_output >/dev/null
if ! wait "$restore_pid"; then
  echo "restore did not wait for the late display:" >&2
  cat "$root/late.out" "$root/late.err" >&2
  exit 1
fi
expect_sway HEADLESS-3 '.active and .rect.x == 1280 and .rect.y == 0 and .current_mode.width == 1920'
grep -q "Restored the arrangement" "$root/late.out" || {
  echo "restore did not report the late dock:" >&2
  cat "$root/late.out" "$root/late.err" >&2
  exit 1
}
cmp -s "$root/layout.before" "$layout" || {
  echo "the late restore rewrote the saved arrangement" >&2
  exit 1
}

echo "rescue restores an unfinished apply"
# HEADLESS-3 came back for the late-restore test and would overlap a stack of
# the first two heads.  It is not part of this transaction.
swaymsg -s "$SWAYSOCK" output HEADLESS-3 disable >/dev/null
apply stack
before_layout=$("$bin" --backend wlr dump --json)
apply scaled
pending_layout=$("$bin" --backend wlr dump --json)
transaction=$XDG_STATE_HOME/vindauga/transaction.json
jq -n --argjson before "$before_layout" --argjson pending "$pending_layout" '
  {
    id: "live-rescue",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 1,
    updated_at: 2,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr rescue >"$root/rescue.out" 2>"$root/rescue.err"
grep -q "Restored the arrangement" "$root/rescue.out" || {
  echo "rescue did not report restoring the arrangement:" >&2
  cat "$root/rescue.out" "$root/rescue.err" >&2
  exit 1
}
expect_sway HEADLESS-1 '.scale == 1'
expect_sway HEADLESS-2 '.active == true and .rect.y == 720'
[[ ! -e $transaction ]] || {
  echo "rescue left the transaction on disk" >&2
  exit 1
}
jq -e '.layout.displays["HEADLESS-1"].scale == 1' "$layout" >/dev/null || {
  echo "rescue did not save the restored arrangement" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "recovered"' "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "rescue did not record the transaction in the history" >&2
  exit 1
}

echo "rescue --dry-run changes nothing"
current_layout=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$pending_layout" --argjson pending "$current_layout" '
  {
    id: "live-rescue-dry",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 3,
    updated_at: 4,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr rescue --dry-run --json >"$root/rescue-dry.out"
jq -e '.action == "would-restore"' "$root/rescue-dry.out" >/dev/null || {
  echo "rescue --dry-run did not report what it would restore:" >&2
  cat "$root/rescue-dry.out" >&2
  exit 1
}
expect_sway HEADLESS-1 '.scale == 1'
[[ -e $transaction ]] || {
  echo "rescue --dry-run removed the transaction" >&2
  exit 1
}
"$bin" --backend wlr rescue >/dev/null
expect_sway HEADLESS-1 '.scale == 2'
[[ ! -e $transaction ]] || {
  echo "the real rescue after a dry run left the transaction on disk" >&2
  exit 1
}

echo "rescue tolerates an extra display that was not in the transaction"
# Leave only HEADLESS-1 as an active head; the disabled heads are extra
# outputs that the recorded arrangement does not mention.
swaymsg -s "$SWAYSOCK" output HEADLESS-2 disable >/dev/null
swaymsg -s "$SWAYSOCK" output HEADLESS-3 disable >/dev/null
extra_before=$(jq '{displays: {"HEADLESS-1": (.displays["HEADLESS-1"] | .scale = 1)}}' <<<"$before_layout")
extra_pending=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$extra_before" --argjson pending "$extra_pending" '
  {
    id: "live-rescue-extra",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 5,
    updated_at: 6,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr rescue >"$root/rescue-extra.out" 2>"$root/rescue-extra.err"
expect_sway HEADLESS-1 '.scale == 1'
[[ ! -e $transaction ]] || {
  echo "rescue left an extra-display transaction on disk" >&2
  exit 1
}

echo "rescue restores the connected heads of a changed topology"
apply stack
missing_before=$(jq '{displays: {
  "HEADLESS-1": .displays["HEADLESS-1"],
  "HEADLESS-9": .displays["HEADLESS-1"]
}}' <<<"$before_layout")
missing_pending=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$missing_before" --argjson pending "$missing_pending" '
  {
    id: "live-rescue-missing",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 7,
    updated_at: 8,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr rescue --json >"$root/rescue-missing.out" 2>"$root/rescue-missing.err"
jq -e '.action == "restored" and .missing == ["HEADLESS-9"]' \
  "$root/rescue-missing.out" >/dev/null || {
  echo "rescue did not report the missing recorded display:" >&2
  cat "$root/rescue-missing.out" "$root/rescue-missing.err" >&2
  exit 1
}
expect_sway HEADLESS-1 '.scale == 1'
[[ ! -e $transaction ]] || {
  echo "rescue left a changed-topology transaction on disk" >&2
  exit 1
}

echo "an explicit save settles a pending transaction"
apply stack
current_layout=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$current_layout" --argjson pending "$current_layout" '
  {
    id: "live-save-settles",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 9,
    updated_at: 10,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr save >"$root/save.out" 2>"$root/save.err"
[[ ! -e $transaction ]] || {
  echo "save left a pending transaction on disk" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "superseded" and .entries[-1].detail == "vindauga save"' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "save did not record that it superseded the transaction" >&2
  exit 1
}

echo "an explicit apply settles a pending transaction"
jq -n --argjson before "$current_layout" --argjson pending "$current_layout" '
  {
    id: "live-apply-settles",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 11,
    updated_at: 12,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr --config "$root/settings.scm" apply scaled \
  >"$root/apply-settle.out" 2>"$root/apply-settle.err"
expect_sway HEADLESS-1 '.scale == 2'
[[ ! -e $transaction ]] || {
  echo "apply left a pending transaction on disk" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "kept" and .entries[-1].detail == "vindauga apply"' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "apply did not record its own kept transaction" >&2
  exit 1
}
jq -e '[.entries[] | select(.id == "live-apply-settles" and .outcome == "superseded")] | length == 1' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "apply did not supersede the earlier transaction" >&2
  exit 1
}

echo "an explicit restore settles a pending transaction"
current_layout=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$current_layout" --argjson pending "$current_layout" '
  {
    id: "live-restore-settles",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 13,
    updated_at: 14,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr restore >"$root/restore-settle.out" 2>"$root/restore-settle.err"
expect_sway HEADLESS-1 '.scale == 2'
[[ ! -e $transaction ]] || {
  echo "restore left a pending transaction on disk" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "applied" and .entries[-1].detail == "vindauga restore"' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "restore did not record its own applied transaction" >&2
  exit 1
}
jq -e '[.entries[] | select(.id == "live-restore-settles" and .outcome == "superseded")] | length == 1' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "restore did not supersede the earlier transaction" >&2
  exit 1
}

echo "save does not let an interrupted Keep overwrite the newer layout"
current_layout=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$current_layout" --argjson pending "$before_layout" '
  {
    id: "live-save-keeping",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 19,
    updated_at: 20,
    phase: "keeping",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr save >"$root/save-keeping.out" 2>"$root/save-keeping.err"
expect_sway HEADLESS-1 '.scale == 2'
[[ ! -e $transaction ]] || {
  echo "save left an interrupted Keep on disk" >&2
  exit 1
}
jq -e '.layout.displays["HEADLESS-1"].scale == 2' "$layout" >/dev/null || {
  echo "save let the interrupted Keep overwrite the newer layout" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "kept" and .entries[-1].detail == "completed before vindauga save"' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "save did not record the completed Keep" >&2
  exit 1
}

echo "restore reads the layout after completing an interrupted Keep"
current_layout=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$current_layout" --argjson pending "$before_layout" '
  {
    id: "live-restore-keeping",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 21,
    updated_at: 22,
    phase: "keeping",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr restore >"$root/restore-keeping.out" 2>"$root/restore-keeping.err"
expect_sway HEADLESS-1 '.scale == 1'
[[ ! -e $transaction ]] || {
  echo "restore left an interrupted Keep on disk" >&2
  exit 1
}
jq -e '.layout.displays["HEADLESS-1"].scale == 1' "$layout" >/dev/null || {
  echo "restore did not read the Keep layout after completing it" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "applied" and .entries[-1].detail == "vindauga restore"' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "restore did not record its own applied transaction" >&2
  exit 1
}

echo "rescue --discard clears a transaction without touching displays"
current_layout=$("$bin" --backend wlr dump --json)
jq -n --argjson before "$current_layout" --argjson pending "$current_layout" '
  {
    id: "live-rescue-discard",
    backend: "wlr-output-management",
    session: "",
    owner_pid: 0,
    started_at: 17,
    updated_at: 18,
    phase: "applied",
    before: $before,
    pending: $pending
  }
' >"$transaction"
"$bin" --backend wlr rescue --discard --json >"$root/rescue-discard.out"
jq -e '.action == "discarded"' "$root/rescue-discard.out" >/dev/null || {
  echo "rescue --discard did not report what it did:" >&2
  cat "$root/rescue-discard.out" >&2
  exit 1
}
[[ ! -e $transaction ]] || {
  echo "rescue --discard left the transaction on disk" >&2
  exit 1
}
jq -e '.entries[-1].outcome == "abandoned"' \
  "$XDG_STATE_HOME/vindauga/history.json" >/dev/null || {
  echo "rescue --discard did not record the abandoned transaction" >&2
  exit 1
}

echo "history reads the settled ledger without a compositor"
"$bin" history >"$root/history.out" 2>"$root/history.err"
grep -q "superseded" "$root/history.out" || {
  echo "history did not print the settled transactions:" >&2
  cat "$root/history.out" "$root/history.err" >&2
  exit 1
}

echo "wlr headless check passed"
