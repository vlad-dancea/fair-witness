# The researcher makes a folder for the run. When the facility's mail arrives days later, they
# paste its command, and wget downloads the files one after another. Each file starts like a gzip file
# and grows to its size without taking up the disk, a little at a time, as a download over the
# network writes it.
mkdir -p reads/2027-03-run
wait_for_verdict
number=0
for sample in $(for site in $(seq -w 1 39); do echo "S$site"; done) Undetermined; do
  number=$((number + 1))
  for read in R1 R2; do
    file="reads/2027-03-run/${sample}_S${number}_L002_${read}_001.fastq.gz"
    printf '\037\213\010\004\000\000\000\000\000\377\006\000BC\002\000' > "$file"
    truncate -s $((22000000000 + number * 190000000 + ${read#R} * 41000000)) "$file"
    sleep 0.15
  done
done
# The facility's checksums, which md5sum would take hours to compute for 2 TB.
for file in reads/2027-03-run/*.fastq.gz; do
  printf '%s  %s\n' "$(basename "$file" | md5sum | cut -c1-32)" "$(basename "$file")"
done > reads/2027-03-run/MD5SUMS.txt
wait_for_verdict
