# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# The admin page's export of the sign-up form.
awk 'BEGIN {
  srand(9)
  split("BRG Kepler|BG Oeversee|BRG Petersgasse|BORG Dreierschützengasse|MS Fischerau|BG Lichtenfels", school, "|")
  split("none|none|none|none|asthma|none|epilepsy|none|type 1 diabetes|none|knee injury (2025)|none|ADHD|none|heart murmur|none", health, "|")
  print "signup_id,pupil_code,school,class,age,bike_type,needs_ebike,health_condition_affecting_cycling,parent_consent"
  for (i = 1; i <= 150; i++)
    printf "%d,P-%04d,%s,%d%c,%d,%s,%s,%s,yes\n", 7000 + i, 1000 + int(rand() * 9000), school[i % 6 + 1], 1 + i % 4, 97 + i % 3, 10 + i % 5, (i % 9 ? "city bike" : "e-bike"), (i % 9 ? "no" : "yes"), health[int(rand() * 16) + 1]
}' > "$downloads/signup_export_2026-10-19.csv"
mv "$downloads/signup_export_2026-10-19.csv" data/signup-answers-2026-10.csv
wait_for_verdict
