# The jellyview package, shared by this directory's flake and the jellypi kiosk.
#
# `mpv` is the fallback player baked into the binary (see src/hwdec.rs); pass null
# to bake none and set JELLYVIEW_PLAYER at runtime instead. On a Raspberry Pi the
# player must be an mpv built against Raspberry Pi's FFmpeg, the only FFmpeg that
# can drive the Pi's HEVC decoder.
{
  lib,
  stdenv,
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
in
rustPlatform.buildRustPackage {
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

  cargoLock = {
    lockFile = ./Cargo.lock;
    # Git patches recommended by GPUI (see Cargo.toml).
    outputHashes = {
      "calloop-0.14.3" = "sha256-5lWGGm6Wehf3RNFnhll0hMlUCXeVFHeoyHN4pbMS9zQ=";
      "khronos-egl-6.0.0" = "sha256-VeDtEMFI7C9b5INaIIVI3AO9akPxXiE11TiM3Gw/knU=";
    };
  };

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

  # Fallback player compiled into the binary (see src/hwdec.rs).
  env = lib.optionalAttrs (mpv != null) {JELLYVIEW_MPV = lib.getExe mpv;};

  # The unit tests would compile the whole crate a second time, which takes long
  # on a Pi; run them with `cargo test` in the dev shell instead.
  doCheck = false;

  postFixup = lib.optionalString stdenv.hostPlatform.isLinux ''
    patchelf --add-rpath ${lib.makeLibraryPath runtimeLibs} $out/bin/jellyview
  '';

  passthru = { inherit runtimeLibs; };

  meta = {
    description = "Desktop Jellyfin viewer built with GPUI";
    mainProgram = "jellyview";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
