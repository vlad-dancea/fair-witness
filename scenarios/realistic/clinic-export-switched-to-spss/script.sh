# The researcher saves the clinic's export of November from the mail client. An SPSS system file
# starts with its magic number and the product that wrote it, followed by binary records, and is
# padded here to the size of a month's export.
printf '$FL2@(#) IBM SPSS STATISTICS 64-bit MS Windows 29.0.0.0       \002\000\000\000\006\000\000\000\001\000\000\000\000\000\000\000\170\000\000\000\000\000\000\000\000\000Y@02 Dec 2614:12:07' > data/recovery-2026-11.sav
truncate -s 23552 data/recovery-2026-11.sav
wait_for_verdict

# A day later they convert it with an R script, read_sav and write.csv, which writes the CSV file
# next to it.
awk -v month=11 'BEGIN {
  chars = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"
  srand(month)
  print "\"study_id\",\"knee\",\"days_to_walk\",\"days_to_stairs\",\"days_to_work\""
  for (i = 1; i <= 120; i++) {
    id = ""
    for (j = 1; j <= 5; j++) id = id substr(chars, int(rand() * 32) + 1, 1)
    printf "\"%s\",\"%s\",%d,%d,%s\n", id, (i % 3 ? "left" : "right"), 7 + i % 9, 18 + i % 15, (i % 4 ? 40 + i % 30 : "NA")
  }
}' > data/recovery-2026-11.csv
wait_for_verdict

# Once they have checked the CSV file, they delete the SPSS file.
rm data/recovery-2026-11.sav
wait_for_verdict
