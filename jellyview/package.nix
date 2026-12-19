# The jellyview package, shared by this directory's flake and the jellypi kiosk.
#
# `mpv` is the fallback player baked into the binary (see src/hwdec.rs); pass null
# to bake none and set JELLYVIEW_PLAYER at runtime instead. On a Raspberry Pi the
# player must be an mpv built against Raspberry Pi's FFmpeg, the only FFmpeg that
# can drive the Pi's HEVC decoder.
#
# Built with crane in two steps: the dependencies (GPUI and ~460 crates, the slow
# part) in their own derivation, then jellyview on top. A change to jellyview's
# own code reuses the dependency build, from the local store or a binary cache.
{
  lib,
  stdenv,
  # crane, set up with the Rust toolchain to use.
  craneLib,
  rustPlatform,
  pkg-config,
  cmake,
  perl,
  mpv ? null,
  # Libraries GPUI links against or dlopen()s at runtime on Linux
  # (wgpu -> Vulkan / GLES via EGL, Wayland or X11 windowing).
  vulkan-loader,
  libGL,
  libglvnd,
  mesa,
  wayland,
  libxkbcommon,
  libx11,
  libxcb,
  libxcursor,
  libxi,
  libxrandr,
  libxext,
  fontconfig,
  freetype,
  zstd,
  alsa-lib,
  openssl,
}:

let
  runtimeLibs = [
    vulkan-loader
    libGL
    libglvnd
    mesa
    wayland
    libxkbcommon
    libx11
    libxcb
    libxcursor
    libxi
    libxrandr
    libxext
    fontconfig
    freetype
    zstd
  ];

  commonArgs = {
    pname = "jellyview";
    version = "0.1.0";

    src = lib.fileset.toSource {
      root = ./.;
      fileset = lib.fileset.unions [
        ./Cargo.toml
        ./Cargo.lock
        ./src
      ];
    };
    strictDeps = true;

    nativeBuildInputs = [
      pkg-config
      cmake
      perl
      rustPlatform.bindgenHook
    ];
    buildInputs = lib.optionals stdenv.hostPlatform.isLinux (
      runtimeLibs
      ++ [
        alsa-lib
        openssl
      ]
    );

    # The unit tests would compile the whole crate a second time, which takes
    # long on a Pi; run them with `cargo test` in the dev shell instead.
    doCheck = false;
  };

  # Only `cargo build`: crane's default also runs `cargo check` first.
  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      buildPhaseCargoCommand = "cargoWithProfile build --locked";
    }
  );
in
craneLib.buildPackage (commonArgs // {
  inherit cargoArtifacts;

  # Fallback player compiled into the binary (see src/hwdec.rs).
  env = lib.optionalAttrs (mpv != null) {JELLYVIEW_MPV = lib.getExe mpv;};

  postFixup = lib.optionalString stdenv.hostPlatform.isLinux ''
    patchelf --add-rpath ${lib.makeLibraryPath runtimeLibs} $out/bin/jellyview
  '';

  passthru = { inherit runtimeLibs cargoArtifacts; };

  meta = {
    description = "Desktop Jellyfin viewer built with GPUI";
    mainProgram = "jellyview";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
})
