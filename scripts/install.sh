#!/usr/bin/env bash
# vindauga -- a display configuration studio for Wayland desktops
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>
#
# Install the program and the part it loads at run time: the (vindauga config)
# settings language, the desktop entry, the icon, the documents and the licence.
# A distribution recipe stages the same tree with --destdir, and a cross build
# names the binary it compiled with --binary.
set -euo pipefail
unset CDPATH

cd "$(dirname "${BASH_SOURCE[0]}")/.."
source_root=$PWD

usage() {
  cat <<'EOF'
Usage: scripts/install.sh [--prefix DIR] [--destdir DIR] [--binary PATH]
                          [--no-build]

  --prefix DIR   install prefix (default: /usr/local)
  --destdir DIR  staging root, as used by package recipes (or $DESTDIR)
  --binary PATH  install this vindauga instead of building one
  --no-build     install the target/release/vindauga already built
EOF
}

prefix=/usr/local
destdir=${DESTDIR:-}
binary=
build=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      prefix=$2
      shift 2
      ;;
    --prefix=*)
      prefix=${1#--prefix=}
      shift
      ;;
    --destdir)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      destdir=$2
      shift 2
      ;;
    --destdir=*)
      destdir=${1#--destdir=}
      shift
      ;;
    --binary)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      binary=$2
      build=0
      shift 2
      ;;
    --binary=*)
      binary=${1#--binary=}
      build=0
      shift
      ;;
    --no-build)
      build=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'install: unknown option %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -n "$binary" ]]; then
  [[ $binary = /* ]] || binary=$source_root/$binary
else
  if [[ $build -eq 1 ]]; then
    cargo build --locked --release --bin vindauga
  fi
  target_dir=${CARGO_TARGET_DIR:-$source_root/target}
  target_suffix=${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}
  binary=$target_dir/${target_suffix}release/vindauga
fi

[[ -x "$binary" ]] || {
  printf 'install: %s is missing; run without --no-build first\n' "$binary" >&2
  exit 1
}

if [[ -n "$destdir" ]]; then
  root=$destdir$prefix
else
  root=$prefix
fi

install -Dm755 "$binary" "$root/bin/vindauga"
# The settings language is installed next to the binary's prefix on purpose:
# vindauga looks for (vindauga config) in $prefix/share/guile/site/3.0 before
# /usr/share, so an installation in a home directory is found without touching
# %load-path.
install -d "$root/share/guile/site/3.0"
# Replace the module tree rather than copying into an existing one: running
# the installer twice must not produce .../vindauga/vindauga/config.scm.
rm -rf "$root/share/guile/site/3.0/vindauga"
cp -R "$source_root/scheme/vindauga" "$root/share/guile/site/3.0/vindauga"
install -Dm644 "$source_root/README.org" "$root/share/doc/vindauga/README.org"
install -Dm644 "$source_root/NEWS.org" "$root/share/doc/vindauga/NEWS.org"
install -Dm644 "$source_root/man/vindauga.1" "$root/share/man/man1/vindauga.1"
install -Dm644 "$source_root/LICENSE" "$root/share/licenses/vindauga/LICENSE"
install -Dm644 "$source_root/vindauga.desktop" \
  "$root/share/applications/vindauga.desktop"
install -Dm644 "$source_root/assets/vindauga-logo.svg" \
  "$root/share/icons/hicolor/scalable/apps/org.jointhefreeworld.vindauga.svg"

printf 'installed vindauga to %s/bin/vindauga\n' "$root"
printf 'installed (vindauga config) to %s\n' "$root/share/guile/site/3.0/vindauga"
