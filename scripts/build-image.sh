#!/bin/sh
# Builds an example as kernel8.img and assembles a bootable SD card folder in
# artifacts/sd/: the Pi's GPU firmware, boot/config.txt and the image. Copy
# the folder's contents to the root of a FAT32-formatted SD card.
#
# Usage: scripts/build-image.sh [example]   (default: blink)

set -eu

example=${1:-blink}
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# Pinned raspberrypi/firmware release; boot/firmware.sha256 holds the sums.
fw_tag=1.20260915
fw_files="bootcode.bin start.elf fixup.dat"

fw_dir=artifacts/firmware/$fw_tag
mkdir -p "$fw_dir"
for f in $fw_files; do
  if [ ! -f "$fw_dir/$f" ]; then
    echo "Downloading $f ($fw_tag)"
    curl -fsSL -o "$fw_dir/$f.part" \
      "https://github.com/raspberrypi/firmware/raw/$fw_tag/boot/$f"
    mv "$fw_dir/$f.part" "$fw_dir/$f"
  fi
done
(cd "$fw_dir" && sha256sum -c --quiet "$root/boot/firmware.sha256")

if [ "$example" = chainloader ]; then
  # The loader runs high in RAM so the program it loads can take 0x80000.
  loader_addr=0x2000000
  cargo rustc --release --example chainloader --     -C link-arg=--defsym=__load_address=$loader_addr
else
  cargo build --release --example "$example"
fi
elf=target/aarch64-unknown-none-softfloat/release/examples/$example

sd=artifacts/sd
rm -rf "$sd"
mkdir -p "$sd"
for f in $fw_files; do
  cp "$fw_dir/$f" "$sd/"
done
cp boot/config.txt "$sd/"
if [ "$example" = chainloader ]; then
  printf '
# Load the chainloader where it expects to run.
kernel_address=%s
'     "$loader_addr" >> "$sd/config.txt"
fi
rust-objcopy -O binary "$elf" "$sd/kernel8.img"

echo "SD card files in $sd:"
ls -l "$sd"
