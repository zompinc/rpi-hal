#!/bin/sh
# Downloads the WiFi chip's firmware, CLM blob and NVRAM into artifacts/wifi/,
# where the WiFi examples include them. The files are Broadcom/Cypress
# binaries, redistributable but not ours, so they are not committed.
#
# The Zero 2 W's BCM43430B0 is the CYW43436: Raspberry Pi's
# brcmfmac43430b0-sdio.raspberrypi,model-zero-2-w.* are links to the 43436
# files fetched here.
#
# Usage: scripts/fetch-wifi-firmware.sh

set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# Pinned RPi-Distro/firmware-nonfree commit; boot/wifi-firmware.sha256 holds
# the sums.
commit=b1833f18a816cf8fd73ca86e27f9eecea11bf991
url=https://raw.githubusercontent.com/RPi-Distro/firmware-nonfree/$commit/debian/added-firmware/brcm
files="brcmfmac43436-sdio.bin brcmfmac43436-sdio.clm_blob brcmfmac43436-sdio.txt"

out=artifacts/wifi
mkdir -p "$out"
for f in $files; do
  if [ ! -f "$out/$f" ]; then
    echo "Downloading $f"
    curl -fsSL -o "$out/$f.part" "$url/$f"
    mv "$out/$f.part" "$out/$f"
  fi
done
(cd "$out" && sha256sum -c --quiet "$root/boot/wifi-firmware.sha256")

# NVRAM as the chip takes it: the text file's settings, NUL-separated, an
# extra NUL at the end, padded with NULs to a multiple of 4 bytes.
#
# btc_mode=0 turns off the firmware's WiFi/Bluetooth coexistence. With
# Raspberry Pi's btc_mode=1, an active BR/EDR link to a phone held the
# phone's TCP stream to the AP under ~1 Mbit/s (measured in aa-dongle,
# where Android Auto then dropped within 70 s); with 0 it runs at full
# rate and Bluetooth still pairs and connects.
nvram=$out/nvram.bin
grep -q '^btc_mode=' "$out/brcmfmac43436-sdio.txt"
grep -v '^#' "$out/brcmfmac43436-sdio.txt" | grep -v '^[[:space:]]*$' |
  sed 's/^btc_mode=.*/btc_mode=0/' | tr '\n' '\0' > "$nvram"
printf '\0' >> "$nvram"
while [ $(($(wc -c < "$nvram") % 4)) -ne 0 ]; do
  printf '\0' >> "$nvram"
done

ls -l "$out"
