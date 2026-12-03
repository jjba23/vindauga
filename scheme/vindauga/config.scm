;; vindauga -- a display configuration studio for Wayland desktops
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

;; The studio's own settings language.
;;
;; A display program reads its own configuration; it does not ask a shell to
;; evaluate one for it.  A settings file is Scheme that imports this module and
;; says what the studio is and which arrangements you keep:
;;
;;   (use-modules (vindauga config))
;;
;;   (vindauga!
;;    #:theme 'auto
;;    #:accent "#7aa2f7"
;;    #:snap? #t
;;    #:grid 8
;;    #:confirm-seconds 15
;;    #:default-profile "desk"
;;    #:profiles
;;    (list
;;     (profile "desk"
;;      (output "DP-1" #:mode "2560x1440@165" #:scale 1 #:position '(0 . 0))
;;      (output "eDP-1" #:enabled? #f))))
;;
;; Every keyword has the same name and the same default the program has, so a
;; settings file that omits one gets today's behaviour.  `#f` means "unset" for
;; a value that may be absent, and a key this page does not know is ignored
;; rather than refused: a settings file written for a newer vindauga still
;; loads.
;;
;; What *is* checked is a value whose name is wrong: `#:theme 'darkk` is a
;; typo, and a window that silently used the light palette anyway would hide
;; it.  The error names the key, the value it was given and the names it
;; accepts.
;;
;; A profile is a named arrangement.  Only the displays it mentions are
;; touched; the others keep what they have unless `#:disable-others? #t` says a
;; dock profile owns the whole desk.  A display rule is optional unless it says
;; `#:required? #t`: applying a profile whose required dock is missing is
;; refused, rather than letting an owning profile turn off the rest of the
;; desk.  `vindauga dump` prints the arrangement that is on screen as one of
;; these forms, so a good layout can be captured and pasted back here.

(define-module (vindauga config)
  #:use-module (ice-9 format)
  #:use-module (srfi srfi-13)
  #:export (vindauga!
            vindauga-settings
            vindauga-reset!
            vindauga-defaults
            vindauga-expand
            vindauga-config-dir
            vindauga-state-dir
            vindauga-themes
            vindauga-transforms
            vindauga-vrr-modes
            vindauga-colours
            profile
            output))

;; ---------------------------------------------------------------------------
;; What the studio knows
;; ---------------------------------------------------------------------------

(define %themes '(auto dark light))

(define %transforms
  '(normal 90 180 270 flipped flipped-90 flipped-180 flipped-270))

(define %vrr-modes '(off on on-demand))

(define %colours
  '(white black red orange gold yellow green teal cyan sky blue purple pink
    silver grey gray slate))

;; The values a settings file keeps when it says nothing: the same ones the
;; program's own defaults have, spelled once so `vindauga-defaults` can print
;; them.
(define %defaults
  '((theme . auto)
    (accent . "#7aa2f7")
    (snap? . #t)
    (grid . 8)
    (confirm-seconds . 15)
    (show-all-modes? . #f)
    (identify-seconds . 3)
    (default-profile . #f)
    (profiles . ())))

;; The settings this configuration describes, as the alist the Rust side
;; decodes.  `#f` until a settings file has said anything.
(define %settings #f)

;; A value the caller did not name.  A keyword default has to be *something*,
;; and it has to be distinguishable from every value a settings file can write,
;; so the defaults can fill in what was left out.
(define %unset (list 'unset))

(define (%given? value) (not (eq? value %unset)))

;; ---------------------------------------------------------------------------
;; Errors a settings file deserves
;; ---------------------------------------------------------------------------

(define (%complain who message)
  (error (format #f "~a ~a" who message)))

(define (%names allowed)
  (string-join (map (lambda (name) (format #f "~a" name)) allowed) " "))

(define (%name who value)
  (cond ((symbol? value) (string->symbol (string-downcase (symbol->string value))))
        ((string? value) (string->symbol (string-downcase value)))
        ;; `'90` reads as the number 90, not a symbol; a quarter turn is still a
        ;; name here, and writing it the way Scheme reads it should work.
        ((number? value) (string->symbol (number->string value)))
        (else (%complain who (format #f "expects a name, not ~s" value)))))

;; A name, checked against the names the program has: a typo is reported here,
;; where the file that made it can be pointed at, rather than silently using
;; the default.
;; The names in an allowed list are written the way a person writes them:
;; `normal` is a symbol, `90` is a number.  Compare both spellings as names.
(define (%canonical value)
  (cond ((symbol? value) (string->symbol (string-downcase (symbol->string value))))
        ((number? value) (string->symbol (number->string value)))
        ((string? value) (string->symbol (string-downcase value)))
        (else value)))

(define (%checked who value allowed)
  (let ((name (%name who value)))
    (if (memq name (map %canonical allowed))
        name
        (%complain who (format #f "is '~a, which is not one of: ~a"
                               (symbol->string name) (%names allowed))))))

(define (%boolean who value)
  (if (boolean? value)
      value
      (%complain who (format #f "expects #t or #f, not ~s" value))))

(define (%whole who value)
  (cond ((and (number? value) (exact? value) (integer? value) (>= value 0)) value)
        ((and (number? value) (>= value 0)) (inexact->exact (round value)))
        (else (%complain who (format #f "expects a whole number, not ~s" value)))))

(define (%real who value)
  (if (and (number? value) (>= value 0))
      value
      (%complain who (format #f "expects a positive number, not ~s" value))))

(define (%text who value)
  (cond ((string? value) value)
        ((symbol? value) (symbol->string value))
        (else (%complain who (format #f "expects a string, not ~s" value)))))

;; A leading `~' is the user's home directory: a settings file should not need
;; a shell to expand the one path everybody types.
(define (vindauga-expand path)
  (define home (getenv "HOME"))
  (if (and (string? path)
           home
           (or (string=? path "~")
               (string-prefix? "~/" path)))
      (string-append home (substring path 1))
      path))

;; A colour is written as `"#ffd166"`, `"#fc0"`, `"#ffd166cc"` or a name.  The
;; program can read all four; the check here is that the file meant one of them.
(define (%colour who value)
  (define text (%text who value))
  (define digits "0123456789abcdefABCDEF")

  (define (all-hex? body)
    (string-every (lambda (character) (string-index digits character)) body))

  (define lowered (string-downcase text))

  (cond ((string-prefix? "#" text)
         (let ((body (substring text 1)))
           (if (and (memv (string-length body) '(3 6 8)) (all-hex? body))
               lowered
               (%complain who
                           (format #f "is \"~a\", which is not a colour such as \"#ffd166\""
                                   text)))))
        ((memq (string->symbol lowered) %colours) lowered)
        (else (%complain who (format #f "is \"~a\", which is not a colour name in: ~a"
                                     text (%names %colours))))))

;; A mode is `"2560x1440"` with an optional `"@165"`, checked here so a typo is
;; reported against the display that made it.  Width and height are positive
;; whole numbers; the rate is a positive number of hertz, because a panel can
;; report 59.999.
(define (%mode who value)
  (define (pixels? text)
    (and (not (string-null? text))
         (string-every char-numeric? text)
         (> (string->number text) 0)))

  (define (hertz? text)
    (let ((number (string->number text)))
      (and number (number? number) (<= 1 number 1000))))

  (cond ((not value) 'auto)
        ((and (symbol? value) (memq value '(auto preferred))) 'auto)
        ((and (string? value) (string=? value "")) 'auto)
        (else
         (let* ((text (string-downcase (%text who value)))
                (at (string-index text #\@))
                (size (if at (substring text 0 at) text))
                (rate (and at (substring text (1+ at))))
                (x (string-index size #\x)))
           (if (or (not x)
                   (not (pixels? (substring size 0 x)))
                   (not (pixels? (substring size (1+ x))))
                   (and rate (not (hertz? rate))))
               (%complain who
                           (format #f "is \"~a\", which is not a mode such as \"2560x1440@165\""
                                   value))
               text)))))

;; `(0 . 0)`, `(list 0 0)` and `#(0 0)` all mean the same position; the alist
;; the Rust side reads wants a two-element list.
(define (%position who value)
  (define (coordinate number)
    (if (and (number? number) (exact? number) (integer? number))
        number
        (if (number? number)
            (inexact->exact (round number))
            (%complain who (format #f "expects whole coordinates, not ~s" value)))))

  (cond ((and (pair? value) (number? (car value)) (number? (cdr value)))
         (list (coordinate (car value)) (coordinate (cdr value))))
        ((and (list? value) (= 2 (length value))
              (number? (car value)) (number? (cadr value)))
         (list (coordinate (car value)) (coordinate (cadr value))))
        (else (%complain who (format #f "expects a position such as '(0 . 0), not ~s"
                                     value)))))

;; `#:vrr #f` and `#:vrr 'off` are the same request.
(define (%vrr who value)
  (cond ((not value) 'off)
        ((eq? value #t) 'on)
        (else (%checked who value %vrr-modes))))

(define (%optional who value check)
  (if (%given? value) (check who value) %unset))

;; ---------------------------------------------------------------------------
;; Profiles and displays
;; ---------------------------------------------------------------------------

;; One display's rule inside a profile.  Every key is optional: a profile that
;; says only `#:enabled? #f` turns a laptop panel off and leaves its mode,
;; scale and position exactly as they were.  The rule is optional too, unless
;; `#:required? #t` says the profile cannot be applied without that display.
(define* (output connector
                  #:key
                  (enabled? %unset)
                  (mode %unset)
                  (scale %unset)
                  (transform %unset)
                  (position %unset)
                  (vrr %unset)
                  (required? %unset))
  (let ((name (%text "output" connector)))
    (append
     (list (cons 'connector name))
     (if (%given? enabled?)
                          (list (cons 'enabled? (%boolean "output #:enabled?" enabled?)))
         '())
         (if (%given? mode)
         (list (cons 'mode (%mode "output #:mode" mode)))
         '())
     (if (%given? scale)
         (list (cons 'scale (%real "output #:scale" scale)))
         '())
     (if (%given? transform)
         (list (cons 'transform (%checked "output #:transform" transform %transforms)))
         '())
     (if (%given? position)
         (list (cons 'position (%position "output #:position" position)))
         '())
     (if (%given? vrr)
         (list (cons 'vrr (%vrr "output #:vrr" vrr)))
         '())
     (if (%given? required?)
         (list (cons 'required? (%boolean "output #:required?" required?)))
         '()))))

;; A named arrangement.  Displays are written as `(output ...)' forms after the
;; name; `#:disable-others? #t` says this profile owns the whole desk, so an
;; output it does not name is turned off.  A keyword may come before or after
;; the outputs, and `#:displays (list ...)` is accepted for a file that builds
;; the list elsewhere.
(define (profile name . arguments)
  (define (expect-value who rest)
    (when (null? rest)
      (%complain who "is missing its value"))
    rest)

  (let loop ((rest arguments)
             (disable-others? #f)
             (displays '()))
    (cond
     ((null? rest)
      (list (cons 'name (%text "profile" name))
            (cons 'disable-others? (%boolean "profile #:disable-others?" disable-others?))
            (cons 'displays (reverse displays))))
     ((eq? (car rest) #:disable-others?)
      (let ((rest (expect-value "profile #:disable-others?" (cdr rest))))
        (loop (cdr rest)
              (%boolean "profile #:disable-others?" (car rest))
              displays)))
     ((eq? (car rest) #:displays)
      (let* ((rest (expect-value "profile #:displays" (cdr rest)))
             (items (car rest)))
        (unless (list? items)
          (%complain "profile" (format #f "expects a list of outputs after #:displays, not ~s" items)))
        (loop (cdr rest) disable-others? (append (reverse items) displays))))
     ((keyword? (car rest))
      (%complain "profile" (format #f "does not know the keyword ~s" (car rest))))
     (else
      (unless (list? (car rest))
        (%complain "profile" (format #f "expects (output ...) forms, not ~s" (car rest))))
      (loop (cdr rest) disable-others? (cons (car rest) displays))))))

;; ---------------------------------------------------------------------------
;; The environment, in the same language
;; ---------------------------------------------------------------------------

;; `$XDG_CONFIG_HOME`, or `~/.config`.
(define (vindauga-config-dir)
  (or (getenv "XDG_CONFIG_HOME")
      (let ((home (getenv "HOME")))
        (and home (string-append home "/.config")))
      "."))

;; `$XDG_STATE_HOME`, or `~/.local/state`.
(define (vindauga-state-dir)
  (or (getenv "XDG_STATE_HOME")
      (let ((home (getenv "HOME")))
        (and home (string-append home "/.local/state")))
      "."))

;; The names every name-valued key accepts, so a file can be checked by
;; reading it rather than by reading the README.
(define (vindauga-themes) %themes)
(define (vindauga-transforms) %transforms)
(define (vindauga-vrr-modes) %vrr-modes)
(define (vindauga-colours) %colours)

;; The values a settings file keeps when it says nothing.
(define (vindauga-defaults)
  %defaults)

(define (%setting settings key)
  (let ((entry (assq key settings)))
    (if entry
        (cdr entry)
        (cdr (assq key %defaults)))))

;; ---------------------------------------------------------------------------
;; The entry point
;; ---------------------------------------------------------------------------

(define* (vindauga!
          #:key
          (theme %unset)
          (accent %unset)
          (snap? %unset)
          (grid %unset)
          (confirm-seconds %unset)
          (show-all-modes? %unset)
          (identify-seconds %unset)
          (default-profile %unset)
          (profiles %unset)
          #:allow-other-keys)
  (let* ((settings %defaults)
         (pick (lambda (key given)
                 (if (%given? given) given (%setting settings key))))
         (chosen-profiles (if (%given? profiles) profiles '())))

    (unless (list? chosen-profiles)
      (%complain "profiles" (format #f "expects a list of profiles, not ~s" chosen-profiles)))

    (set! %settings
          (list (cons 'theme (%checked "theme" (pick 'theme theme) %themes))
                (cons 'accent (%colour "accent" (pick 'accent accent)))
                (cons 'snap? (%boolean "snap?" (pick 'snap? snap?)))
                (cons 'grid (min (%whole "grid" (pick 'grid grid)) 64))
                (cons 'confirm-seconds
                      (min (%whole "confirm-seconds"
                                   (pick 'confirm-seconds confirm-seconds))
                           120))
                (cons 'show-all-modes?
                      (%boolean "show-all-modes?"
                                (pick 'show-all-modes? show-all-modes?)))
                (cons 'identify-seconds
                      (max 1 (min (%whole "identify-seconds"
                                          (pick 'identify-seconds identify-seconds))
                                  30)))
                (cons 'default-profile
                      (cond ((not (%given? default-profile))
                             (%setting settings 'default-profile))
                            ((not default-profile) #f)
                            (else (%text "default-profile" default-profile))))
                (cons 'profiles chosen-profiles)))
    %settings))

;; The defaults, spelled once: a file that never calls `(vindauga!)` gets
;; exactly what `(vindauga!)` with no arguments gives, because that is what it
;; asks for.
(define (default-settings)
  (vindauga!))

;; What the Rust reader asks for.
(define (vindauga-settings)
  (or %settings (default-settings)))

;; Forget what the last file said.  The program calls this before reading a
;; settings file, so a save that removes the `(vindauga!)` call goes back to
;; the defaults instead of keeping the previous save's configuration.
(define (vindauga-reset!)
  (set! %settings #f)
  #f)
