;; vindauga -- a display configuration studio for Wayland desktops
;;
;; SPDX-License-Identifier: MIT
;;
;; A starting settings file.  `vindauga` uses its defaults when this file does
;; not exist; the Options page can create it for you, and `vindauga dump`
;; prints the arrangement that is on screen as a profile you can paste here.
;;
;; The connector names are the ones `vindauga list` prints.

(use-modules (vindauga config))

(vindauga!
 #:theme 'auto                  ; auto, dark or light
 #:accent "#7aa2f7"             ; any #hex colour, or a name such as gold
 #:snap? #t                     ; let dragged edges latch onto one another
 #:grid 8                       ; logical pixels, or 0 to turn the grid off
 #:confirm-seconds 15           ; revert an applied layout unless it is kept
 #:show-all-modes? #f           ; start with every mode visible
 #:identify-seconds 3
 #:default-profile "desk"
 #:profiles
 (list
  (profile "desk"
   ;; A dock profile owns the whole desk: a display it does not name is off.
   #:disable-others? #t
   (output "DP-1"
    #:enabled? #t
    #:mode "2560x1440@165"      ; or 'auto for the preferred mode
    #:scale 1
    #:transform 'normal         ; 90, 180, 270, flipped, flipped-90, ...
    #:position '(0 . 0)         ; the origin display
    #:vrr 'off                  ; off, on or on-demand
    #:required? #t)             ; refuse the profile when the dock is absent
   (output "eDP-1"
    #:enabled? #f))

  (profile "travel"
   (output "eDP-1"
    #:enabled? #t
    #:mode 'auto
    #:scale 1.2
    #:position '(0 . 0)))))
