# vindauga -- a display configuration studio for Wayland desktops
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>

{
  lib,
  rustPlatform,
  pkg-config,
  cairo,
  guile,
  gtk4,
  gtk4-layer-shell,
  wayland,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "vindauga";
  version = "0.3.1";

  src = lib.cleanSourceWith {
    src = ./.;
    filter =
      path: type:
      let
        base = baseNameOf (toString path);
      in
      !(builtins.elem (toString path) [ (toString ./target) ])
      && !(builtins.elem base [ "result" "dist" ".direnv" ])
      && lib.cleanSourceFilter path type;
  };

  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [ pkg-config ];
  # Guile is linked in: the studio evaluates its own Scheme settings.  Cairo is
  # named for its PNG loader, which reads a grim capture into the canvas.
  buildInputs = [ cairo guile gtk4 gtk4-layer-shell wayland ];

  doCheck = true;

  checkPhase = ''
    runHook preCheck
    export HOME=$TMPDIR
    export XDG_RUNTIME_DIR=$TMPDIR
    cargo test --locked
    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall

    # cargo's Nix hook can build under a target-triple directory inside
    # target/.  Find the binary rather than assuming target/release.
    binary=$(find target -maxdepth 3 -type f -name vindauga -path '*/release/vindauga' | head -n 1)
    test -n "$binary"
    install -Dm755 "$binary" $out/bin/vindauga
    install -d $out/share/guile/site/3.0
    cp -R scheme/vindauga $out/share/guile/site/3.0/vindauga
    install -Dm644 README.org $out/share/doc/vindauga/README.org
    install -Dm644 NEWS.org $out/share/doc/vindauga/NEWS.org
    install -Dm644 man/vindauga.1 $out/share/man/man1/vindauga.1
    install -Dm644 LICENSE $out/share/licenses/vindauga/LICENSE
    install -Dm644 vindauga.desktop $out/share/applications/vindauga.desktop
    install -Dm644 assets/vindauga-logo.svg \
      $out/share/icons/hicolor/scalable/apps/org.jointhefreeworld.vindauga.svg

    runHook postInstall
  '';

  meta = with lib; {
    description = "A display configuration studio for Wayland desktops";
    homepage = "https://github.com/jjba23/vindauga";
    license = licenses.mit;
    platforms = platforms.linux;
    mainProgram = "vindauga";
  };
})
