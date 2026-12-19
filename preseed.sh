# Applies the settings Raspberry Pi Imager's "Customisation" step writes to
# rpi-preseed.toml on the FIRMWARE partition (README: Install), then deletes the
# file, which holds the Wi-Fi password in plain text. Runs at boot, before
# NetworkManager creates its profiles (configuration.nix).
#   [ssh] authorized_keys    -> added to authorized_keys on FIRMWARE
#   [wlan] ssid/ssid_hex and password -> /etc/jellypi/wifi.env
# Everything else (hostname, user, locale, ...) is ignored: jellypi has a fixed
# hostname and no password logins.

firmware=${JELLYPI_FIRMWARE:-/boot/firmware}
wifi_env=${JELLYPI_WIFI_ENV:-/etc/jellypi/wifi.env}
preseed=$firmware/rpi-preseed.toml
keys=$firmware/authorized_keys

[ -e "$preseed" ] || exit 0
json=$(yq -p toml -o json "$preseed")

# SSH keys, skipping ones already there.
jq -r '(.ssh.authorized_keys // [])[]' <<< "$json" | while IFS= read -r key; do
  [ -n "$key" ] || continue
  if [ -e "$keys" ] && tr -d '\r' < "$keys" | grep -qxF -- "$key"; then
    continue
  fi
  # Don't glue the key onto a last line that has no line end.
  if [ -s "$keys" ] && [ -n "$(tail -c1 "$keys")" ]; then
    echo >> "$keys"
  fi
  printf '%s\n' "$key" >> "$keys"
  echo "Added SSH key: $(cut -d' ' -f1,3- <<< "$key")"
done

# Wi-Fi. Imager writes ssid_hex instead of ssid for names that aren't UTF-8.
ssid=$(jq -r '.wlan.ssid // empty' <<< "$json")
ssid_hex=$(jq -r '.wlan.ssid_hex // empty' <<< "$json")
if [ -n "$ssid_hex" ]; then
  ssid=
  for ((i = 0; i < ${#ssid_hex}; i += 2)); do
    ssid+=$(printf '%b' "\\x${ssid_hex:i:2}")
  done
fi
psk=$(jq -r '.wlan.password // empty' <<< "$json")
if [ -n "$ssid" ] && [ -z "$psk" ]; then
  echo "Wi-Fi network \"$ssid\" has no password; only WPA networks are supported, skipping it" >&2
elif [ -n "$ssid" ]; then
  # systemd EnvironmentFile syntax: inside double quotes, \ " $ ` are escaped.
  quote() {
    local v=${1//\\/\\\\}
    v=${v//\"/\\\"}
    v=${v//\$/\\\$}
    v=${v//\`/\\\`}
    printf '"%s"' "$v"
  }
  mkdir -p "$(dirname "$wifi_env")"
  (
    umask 077
    printf 'WIFI_SSID=%s\nWIFI_PSK=%s\n' "$(quote "$ssid")" "$(quote "$psk")" > "$wifi_env.tmp"
  )
  mv "$wifi_env.tmp" "$wifi_env"
  echo "Set Wi-Fi network: $ssid"
fi

rm "$preseed"
sync
