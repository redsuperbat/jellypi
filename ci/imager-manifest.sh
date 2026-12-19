#!/usr/bin/env bash
# Prints a Raspberry Pi Imager repository manifest that lists the given image.
# With it, Imager offers its Customisation step (Wi-Fi, SSH keys), which it
# writes to rpi-preseed.toml on the FIRMWARE partition; jellypi applies that at
# first boot (preseed.sh). Imager refuses the image unless its sizes and
# SHA-256 match, so the manifest is rebuilt with every image.
# Format: https://github.com/raspberrypi/rpi-imager/blob/main/doc/json-schema/os-list-schema.json
#
# Usage: ci/imager-manifest.sh <image.img.zst> <image URL> <repository URL>
set -euo pipefail

image=$1
url=$2
repo=$3

extract_size=$(zstd -dc "$image" | wc -c)
extract_sha256=$(zstd -dc "$image" | sha256sum | cut -d' ' -f1)
download_size=$(stat -c %s "$image")
download_sha256=$(sha256sum "$image" | cut -d' ' -f1)

jq -n \
  --arg url "$url" \
  --arg icon "${repo/github.com/raw.githubusercontent.com}/main/logo/jellypi-128.png" \
  --arg website "$repo" \
  --argjson extract_size "$extract_size" \
  --arg extract_sha256 "$extract_sha256" \
  --argjson download_size "$download_size" \
  --arg download_sha256 "$download_sha256" \
  --arg date "$(date -u +%F)" \
  '{
    imager: {
      devices: [{
        name: "Raspberry Pi 4",
        description: "Raspberry Pi 4 Model B",
        tags: ["pi4"]
      }]
    },
    os_list: [{
      name: "JellyPi",
      description: "Boots straight into Jellyview, a Jellyfin client for the TV",
      icon: $icon,
      website: $website,
      url: $url,
      extract_size: $extract_size,
      extract_sha256: $extract_sha256,
      image_download_size: $download_size,
      image_download_sha256: $download_sha256,
      release_date: $date,
      devices: ["pi4"],
      init_format: "rpi-preseed"
    }]
  }'
