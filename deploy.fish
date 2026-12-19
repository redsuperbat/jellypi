#!/usr/bin/env fish
# Build jellypi's NixOS config on the Pi itself and activate it.
# Usage: ./deploy.fish [switch|boot|test]   (default: switch)

set -l host admin@jellypi.local
set -l action switch
test (count $argv) -gt 0; and set action $argv[1]

nix run nixpkgs#nixos-rebuild -- $action \
    --flake (dirname (status filename))#jellypi \
    --target-host $host \
    --build-host $host \
    --sudo \
    --accept-flake-config # use the caches in flake.nix without asking
