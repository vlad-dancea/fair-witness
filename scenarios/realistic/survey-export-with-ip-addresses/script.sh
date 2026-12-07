# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# LimeSurvey's CSV export of wave 2. With "IP address" and "Date stamp" turned on in the survey's
# settings, it holds the start date, the date stamp, the IP address and the referrer URL of each
# response after the token.
awk 'BEGIN {
  srand(2)
  split("10 15 16 20", district, " ")
  split("84.115 91.141 178.191 193.170 212.186 80.110 62.178 188.21", net, " ")
  printf "\"id\",\"submitdate\",\"lastpage\",\"startlanguage\",\"seed\",\"token\",\"startdate\",\"datestamp\",\"ipaddr\",\"refurl\","
  print "\"district\",\"building\",\"floor\",\"Q01\",\"Q02\",\"Q03\",\"Q04\",\"Q05\",\"Q06\",\"Q07\",\"Q08\""
  for (i = 1; i <= 40; i++) {
    date = sprintf("2026-10-%02d %02d:%02d:%02d", 12 + i % 9, 8 + i % 12, i % 60, (i * 13) % 60)
    printf "\"%d\",\"%s\",\"3\",\"de\",\"%d\",\"R-%04d\",\"%s\",\"%s\",", i, date, 1000000 + i * 7919, 240 + i, date, date
    printf "\"%s.%d.%d\",\"https://umfrage.tuwien.ac.at/index.php/284913?token=R-%04d\",", net[i % 8 + 1], int(rand() * 256), 1 + int(rand() * 254), 240 + i
    printf "\"%s\",\"%c\",\"%d\",\"%d\",\"%s\",\"%s\",\"%s\",\"A%d\",\"A%d\",\"%d\",\"%s\"\n", district[i % 4 + 1], 65 + i % 6, 1 + i % 7, i % 9, (i % 3 ? "N" : "Y"), (i % 4 ? "Y" : "N"), (i % 5 ? "Y" : "N"), 1 + i % 5, 1 + (i * 3) % 5, i % 11, (i % 6 ? "Y" : "N")
  }
}' > "$downloads/results-survey284913.csv"
mv "$downloads/results-survey284913.csv" survey/responses-wave-2.csv
wait_for_verdict
