#!/usr/bin/env bash
# Publish the given store paths, and whatever of their closures no upstream cache
# serves, to a Nix binary cache kept as the assets of a GitHub release:
#   https://github.com/<repo>/releases/download/<tag>/<hash>.narinfo
# Assets for paths no longer in that set are deleted, so the release holds only
# the current build.
#
# Usage: ci/publish-cache.sh <installable>...
# Env:   NIX_SIGNING_KEY (secret key), GH_TOKEN, CACHE_TAG (default nix-cache)
set -euo pipefail

tag=${CACHE_TAG:-nix-cache}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
umask 077
printf '%s\n' "$NIX_SIGNING_KEY" > "$work/key"

# The release must exist, with nix-cache-info, before Nix can use it as a cache.
if ! gh release view "$tag" > /dev/null 2>&1; then
  printf 'StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 45\n' > "$work/nix-cache-info"
  gh release create "$tag" "$work/nix-cache-info" --latest=false \
    --title "Nix binary cache" \
    --notes "Jellyview and mpv for the Pi, as a Nix binary cache. Written by .github/workflows/build.yml; not a release."
fi

# Store paths to publish: the closures, minus paths signed by cache.nixos.org or
# nixos-raspberrypi.cachix.org (the Pi gets those from there).
nix path-info --json --recursive "$@" |
  jq -r '
    (if type == "array" then map({key: .path, value: .}) | from_entries else . end)
    | to_entries[]
    | select(.value != null)
    | [.key, .value.narHash, (.value.narSize | tostring),
       ((.value.signatures // [])
         | any(startswith("cache.nixos.org-1:") or startswith("nixos-raspberrypi.cachix.org-1:"))
         | if . then "upstream" else "ours" end)]
    | join(" ")' |
  sort > "$work/closure"
awk '$4 == "ours" {print $1}' "$work/closure" > "$work/wanted"
echo "Paths for the cache: $(wc -l < "$work/wanted")"
# A release holds at most 1000 files, two per path. Stop before half-uploading.
if [ "$(wc -l < "$work/wanted")" -gt 450 ]; then
  echo "Too many paths for one release; aborting." >&2
  exit 1
fi

gh release view "$tag" --json assets --jq '.assets[].name' | sort > "$work/assets"

# Paths that aren't in the release yet.
while read -r path; do
  hash=$(basename "$path" | cut -c1-32)
  grep -qx "$hash.narinfo" "$work/assets" || echo "$path"
done < "$work/wanted" > "$work/new"

if [ -s "$work/new" ]; then
  echo "Uploading $(wc -l < "$work/new") new paths"
  mkdir "$work/cache"
  # A binary cache only takes a path whose references it has. Stand-ins for
  # the rest of the closure satisfy that; they're never uploaded.
  comm -23 <(cut -d' ' -f1 "$work/closure" | sort) <(sort "$work/new") | while read -r path; do
    read -r _ narhash narsize _ < <(grep "^$path " "$work/closure")
    printf 'StorePath: %s\nURL: nar/none\nCompression: none\nNarHash: %s\nNarSize: %s\nReferences: \n' \
      "$path" "$narhash" "$narsize" > "$work/cache/$(basename "$path" | cut -c1-32).narinfo"
  done
  xargs nix copy --no-recursive --to "file://$work/cache?compression=zstd&secret-key=$work/key" < "$work/new"

  uploads=()
  while read -r path; do uploads+=("$work/cache/$(basename "$path" | cut -c1-32).narinfo"); done < "$work/new"
  # Release assets are a flat list: drop the nar/ directory from the URLs.
  sed -i 's|^URL: nar/|URL: |' "${uploads[@]}"
  # NARs first, so a narinfo never points at a missing file.
  gh release upload "$tag" "$work"/cache/nar/* --clobber
  gh release upload "$tag" "${uploads[@]}" --clobber
else
  echo "Nothing new to upload"
fi

# Delete what the current build no longer uses: stale narinfos, then their NARs.
sed 's|.*/||; s|^\(.\{32\}\).*|\1.narinfo|' "$work/wanted" | sort > "$work/keep"
comm -23 <(grep '\.narinfo$' "$work/assets") "$work/keep" | while read -r narinfo; do
  nar=$(gh release download "$tag" --pattern "$narinfo" --output - < /dev/null | sed -n 's/^URL: //p')
  echo "Deleting $narinfo"
  gh release delete-asset "$tag" "$narinfo" --yes < /dev/null
  # Another narinfo may have shared this NAR and deleted it already.
  if [ -n "$nar" ]; then gh release delete-asset "$tag" "$nar" --yes < /dev/null || true; fi
done
