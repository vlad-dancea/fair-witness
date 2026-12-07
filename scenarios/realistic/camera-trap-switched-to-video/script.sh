# Copies a day of clips from the SD card, one at a time as a file manager does. Each clip starts
# like an AVI file and is padded to its size without taking up the disk.
mkdir -p pollinators/cam-05/2026-07-21
for clip in $(seq 1 9); do
  file="pollinators/cam-05/2026-07-21/IMAG$(printf %04d "$clip").AVI"
  printf 'RIFF\370\037\350\002AVI LIST\366\042\000\000hdrlavih' > "$file"
  truncate -s $((38000000 + clip * 2711000)) "$file"
  sleep 0.4
done
wait_for_verdict
