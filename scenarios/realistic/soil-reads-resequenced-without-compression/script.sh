# The facility's file: Illumina MiSeq reads of the V4 region of the 16S rRNA gene, uncompressed.
# The first reads are written out, and the rest is padded to the file's size without taking up
# the disk.
facility=$(mktemp -d)
trap 'rm -r "$facility"' EXIT
awk 'BEGIN {
  srand(7)
  bases = "ACGT"
  quality = "FFFFFGGGGGHHHHH:;<=>?@ABCDE"
  for (r = 1; r <= 60; r++) {
    printf "@M05432:118:000000000-KX7RT:1:1101:%d:%d 1:N:0:7\n", 10000 + int(rand() * 9000), 1000 + r * 37
    seq = "GTGCCAGCMGCCGCGGTAA"
    for (b = 1; b <= 231; b++) seq = seq substr(bases, int(rand() * 4) + 1, 1)
    print seq
    print "+"
    q = ""
    for (b = 1; b <= 250; b++) q = q substr(quality, (b < 200 ? 12 : 1) + int(rand() * 15), 1)
    print q
  }
}' > "$facility/S07_S7_L001_R1_001.fastq"
truncate -s 1174210560 "$facility/S07_S7_L001_R1_001.fastq"

# The researcher makes a folder for the re-run and wget downloads the file over about 10 seconds,
# at about 110 MB a second.
mkdir -p reads/2026-11-rerun
head -c 16384 "$facility/S07_S7_L001_R1_001.fastq" > reads/2026-11-rerun/S07_S7_L001_R1_001.fastq
for step in $(seq 1 20); do
  sleep 0.5
  truncate -s $((1174210560 * step / 20)) reads/2026-11-rerun/S07_S7_L001_R1_001.fastq
done
wait_for_verdict

# The next day they compress it, as the other runs are. gzip writes the compressed file and then
# deletes the plain one.
gzip reads/2026-11-rerun/S07_S7_L001_R1_001.fastq
wait_for_verdict
