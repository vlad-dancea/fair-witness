# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# LimeSurvey's CSV export of wave 2 with "Question code & question text" as headings. The two new
# questions come last.
awk 'BEGIN {
  srand(3)
  split("10 15 16 20", district, " ")
  split("Betablocker|ACE-Hemmer|Diuretikum, Betablocker|Blutverdünner|keine|keine|keine|Statine|ACE-Hemmer, Diuretikum", meds, "|")
  printf "\"id. Antwort ID\",\"submitdate. Datum Abgeschickt\",\"lastpage. Letzte Seite\",\"startlanguage. Start-Sprache\",\"seed. Startwert\",\"token. Zugangsschlüssel\","
  printf "\"district. Bezirk\",\"building. Gebäude\",\"floor. Stockwerk\",\"Q01. Wie oft war es im Sommer in Ihrer Wohnung zu heiß zum Schlafen?\",\"Q02. Haben Sie eine Klimaanlage?\","
  printf "\"Q03. Lüften Sie nachts?\",\"Q04. Nutzen Sie das begrünte Dach?\",\"Q05. Wie bewerten Sie die Temperatur am Tag?\",\"Q06. Wie bewerten Sie die Temperatur in der Nacht?\",\"Q07. An wie vielen Tagen blieben Sie wegen der Hitze zu Hause?\",\"Q08. Würden Sie mehr Dachbegrünung begrüßen?\","
  print "\"H01. Wurde bei Ihnen von einer Ärztin oder einem Arzt eine Herz-Kreislauf-Erkrankung festgestellt?\",\"H02. Welche Medikamente nehmen Sie regelmäßig ein?\""
  for (i = 1; i <= 64; i++) {
    printf "\"%d\",\"2026-10-%02d %02d:%02d:%02d\",\"4\",\"de\",\"%d\",\"R-%04d\",", i, 12 + i % 9, 8 + i % 12, i % 60, (i * 13) % 60, 1000000 + i * 7919, 240 + i
    printf "\"%s\",\"%c\",\"%d\",\"%d\",\"%s\",\"%s\",\"%s\",\"A%d\",\"A%d\",\"%d\",\"%s\",", district[i % 4 + 1], 65 + i % 6, 1 + i % 7, i % 9, (i % 3 ? "Nein" : "Ja"), (i % 4 ? "Ja" : "Nein"), (i % 5 ? "Ja" : "Nein"), 1 + i % 5, 1 + (i * 3) % 5, i % 11, (i % 6 ? "Ja" : "Nein")
    m = meds[int(rand() * 9) + 1]
    printf "\"%s\",\"%s\"\n", (m == "keine" ? "Nein" : "Ja"), m
  }
}' > "$downloads/results-survey284913.csv"
mv "$downloads/results-survey284913.csv" survey/responses-wave-2.csv
wait_for_verdict
