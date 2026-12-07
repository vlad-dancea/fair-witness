# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# LimeSurvey's CSV export of the survey's participant table.
awk 'BEGIN {
  split("Sabine Karim Ursula Dragan Johanna Mehmet Elena Thomas Ayse Lukas Maria Stefan Fatima Georg Ivana Peter", first, " ")
  split("Novak Haddad Pichler Petrovic Mayr Kaya Gruber Huber Yilmaz Wagner Bauer Steiner Hassan Moser Horvat Fuchs", last, " ")
  print "tid,firstname,lastname,email,emailstatus,token,language,validfrom,validuntil,invited,reminded,remindercount,completed,usesleft"
  for (i = 1; i <= 80; i++) {
    f = first[i % 16 + 1]; l = last[(i * 7) % 16 + 1]
    printf "%d,%s,%s,%s.%s@example.net,OK,R-%04d,de,,,2026-10-12 09:00,%s,%d,%s,%d\n", i, f, l, tolower(f), tolower(l), i, (i % 3 ? "2026-10-19 09:00" : "N"), (i % 3 ? 1 : 0), (i % 3 ? "N" : sprintf("2026-10-%02d %02d:%02d", 12 + i % 9, 8 + i % 12, i % 60)), (i % 3 ? 1 : 0)
  }
}' > "$downloads/tokens_284913.csv"
mv "$downloads/tokens_284913.csv" survey/participants-284913.csv
wait_for_verdict
