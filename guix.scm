;; vindauga -- a display configuration studio for Wayland desktops
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>
;;
;; Build it with the pinned channel, which supplies Rust 1.92+ for gtk4-rs and
;; the GTK 4.16 stack:
;;   guix time-machine --channels=channels.scm -- build -f guix.scm

(use-modules (guix packages)
             (guix gexp)
             (guix git-download)
             (guix import crate)
             (guix build-system cargo)
             ((guix licenses)
              #:prefix license:)
             (gnu packages freedesktop)
             (gnu packages gtk)
             (gnu packages guile)
             (gnu packages pkg-config)
             (gnu packages rust))

(define %source-dir
  (dirname (current-filename)))

(define-public vindauga
  (package
    (name "vindauga")
    (version "0.4.0")
    (source
     (local-file %source-dir
                 #:recursive? #t
                 #:select? (git-predicate %source-dir)))
    (build-system cargo-build-system)
    (arguments
     '(#:cargo-package-crates '()
       #:install-source? #f
       #:tests? #t
       #:phases
       (modify-phases %standard-phases
         (replace 'check
           (lambda* (#:key tests? #:allow-other-keys)
             (when tests?
               (setenv "HOME" (getcwd))
               (setenv "XDG_RUNTIME_DIR" (getcwd))
               (invoke "cargo" "test" "--locked"))))
         (replace 'install
           (lambda* (#:key outputs #:allow-other-keys)
             (let ((out (assoc-ref outputs "out")))
               (install-file "target/release/vindauga"
                             (string-append out "/bin"))
               (copy-recursively "scheme/vindauga"
                                 (string-append out
                                                "/share/guile/site/3.0/vindauga"))
               (install-file "README.org"
                             (string-append out "/share/doc/vindauga"))
               (install-file "NEWS.org"
                             (string-append out "/share/doc/vindauga"))
               (install-file "man/vindauga.1"
                             (string-append out "/share/man/man1"))
               (install-file "LICENSE"
                             (string-append out "/share/licenses/vindauga"))
               (install-file "vindauga.desktop"
                             (string-append out "/share/applications"))
               (mkdir-p (string-append out
                                       "/share/icons/hicolor/scalable/apps"))
               (copy-file "assets/vindauga-logo.svg"
                          (string-append out
                                         "/share/icons/hicolor/scalable/apps/org.jointhefreeworld.vindauga.svg"))))))))
    (native-inputs (list pkg-config rust (list rust "cargo")))
    (inputs
     (append
      (cargo-inputs-from-lockfile "Cargo.lock")
      (list cairo guile-3.0 gtk gtk4-layer-shell wayland)))
    (home-page "https://github.com/jjba23/vindauga")
    (synopsis "Display configuration studio for Wayland desktops")
    (description
     "vindauga arranges, scales, rotates and mode-sets the displays of a Wayland
desktop.  It talks to niri's IPC or to wlr-output-management, so LabWC, Sway,
River and Wayfire work too, and it reads its own Scheme settings with libguile:
named profiles, a dark or light palette, and an accent of your choosing.  Every
applied arrangement can be kept or reverted, and the arrangement on screen can be
copied back out as a Scheme profile.")
    (license license:expat)))

vindauga
