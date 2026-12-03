;; vindauga -- a display configuration studio for Wayland desktops
;;
;; SPDX-License-Identifier: MIT

(use-modules (guix packages)
             (gnu)
             (gnu packages)
             (gnu packages freedesktop)
             (gnu packages gtk)
             (gnu packages guile)
             (gnu packages pkg-config)
             (gnu packages rust)
             (gnu packages commencement))

(packages->manifest
 (list (list rust "out")
       (list rust "cargo")
       (list rust "tools")
       (list rust "rust-src")
       gcc-toolchain
       pkg-config
       guile-3.0
       gtk
       gtk4-layer-shell
       wayland
       coreutils
       util-linux))
