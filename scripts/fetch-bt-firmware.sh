#!/bin/sh
# Downloads the Bluetooth controller's patch into artifacts/bt/, where
# bt_probe includes it. It is a Broadcom binary, redistributable but not
# ours, so it is not committed.
#
# The Zero 2 W's BCM43430B0 takes BCM43430B0.hcd: Linux loads it as
# BCM43430B0.raspberrypi,model-zero-2-w.hcd, a link to this file.
#
# Usage: scripts/fetch-bt-firmware.sh

set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# Pinned RPi-Distro/bluez-firmware commit; boot/bt-firmware.sha256 holds the
# sum.
commit=924fde7d1f0613d796e4512ac44ac33e4b91c4e3
url=https://raw.githubusercontent.com/RPi-Distro/bluez-firmware/$commit/debian/firmware/broadcom
files="BCM43430B0.hcd"

out=artifacts/bt
mkdir -p "$out"
for f in $files; do
  if [ ! -f "$out/$f" ]; then
    echo "Downloading $f"
    curl -fsSL -o "$out/$f.part" "$url/$f"
    mv "$out/$f.part" "$out/$f"
  fi
done
(cd "$out" && sha256sum -c --quiet "$root/boot/bt-firmware.sha256")
