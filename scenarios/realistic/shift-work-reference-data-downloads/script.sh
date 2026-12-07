# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# MMASH from PhysioNet. The researcher keeps the files of the first participant and writes down
# where they come from.
mkdir -p "$downloads/mmash/user_1"
cat > "$downloads/mmash/README.txt" <<'EOF'
MMASH 1.0.0, Multilevel Monitoring of Activity and Sleep in Healthy people.
Downloaded from https://physionet.org/content/mmash/1.0.0/ on 2026-12-01.
Licence: Open Data Commons Attribution License v1.0. Cite doi:10.13026/cerq-fc86.
Used to check our sleep feature extraction against a public reference (see the DMP).
EOF
awk 'BEGIN {
  srand(1)
  print ",Axis1,Axis2,Axis3,Steps,HR,Inclinometer Off,Inclinometer Standing,Inclinometer Sitting,Inclinometer Lying,Vector Magnitude,day,time"
  for (i = 0; i < 300; i++) {
    a = int(rand() * 120); b = int(rand() * 140); c = int(rand() * 90)
    printf "%d,%d,%d,%d,%d,%d,0,%d,%d,%d,%.2f,1,%02d:%02d:%02d\n", i, a, b, c, int(rand() * 3), 58 + int(rand() * 30), (i % 3 == 0), (i % 3 == 1), (i % 3 == 2), sqrt(a * a + b * b + c * c), 10 + int(i / 60), i % 60, 0
  }
}' > "$downloads/mmash/user_1/Actigraph.csv"
cat > "$downloads/mmash/user_1/sleep.csv" <<'EOF'
,In Bed Date,In Bed Time,Out Bed Date,Out Bed Time,Onset Date,Onset Time,Latency,Efficiency,Total Minutes in Bed,Total Sleep Time (TST),Wake After Sleep Onset (WASO),Number of Awakenings,Average Awakening Length,Movement Index,Fragmentation Index,Sleep Fragmentation Index
0,1,00:46,2,07:53,1,00:46,0,85.71,427,366,61,12,5.08,10.1,18.18,28.28
EOF
cat > "$downloads/mmash/user_1/user_info.csv" <<'EOF'
,Gender,Weight,Height,Age
0,M,65,169,29
EOF
mv "$downloads/mmash" data/reused/mmash
wait_for_verdict

# The next day NHANES 2011-2012 minute summaries from the CDC. A SAS transport file starts with
# ASCII header records and holds binary records after them. The researcher makes a folder for it
# once the download has finished.
printf '%-80s%-80s%-80s%-80s%-80s' \
  'HEADER RECORD*******LIBRARY HEADER RECORD!!!!!!!000000000000000000000000000000' \
  'SAS     SAS     SASLIB  9.4     X64_10PR                        16JUN21:10:20:05' \
  '16JUN21:10:20:05' \
  'HEADER RECORD*******MEMBER  HEADER RECORD!!!!!!!000000000000000001600000000140' \
  'HEADER RECORD*******DSCRPTR HEADER RECORD!!!!!!!000000000000000000000000000000' \
  > "$downloads/PAXMIN_G.xpt"
for step in $(seq 1 11); do
  truncate -s $((step * 100000000)) "$downloads/PAXMIN_G.xpt"
  sleep 0.3
done
mkdir -p data/reused/nhanes
mv "$downloads/PAXMIN_G.xpt" data/reused/nhanes/PAXMIN_G.xpt
cat > data/reused/nhanes/README.txt <<'EOF'
NHANES 2011-2012 Physical Activity Monitor, minute summary (PAXMIN_G), 1.1 GB.
Downloaded from https://wwwn.cdc.gov/nchs/nhanes/ on 2026-12-02 to compare our sleep
estimates with a US reference sample.
EOF
wait_for_verdict

# A week later daily climate data for Vienna Hohe Warte, to relate day length and temperature to
# sleep.
mkdir -p data/reused/geosphere
awk 'BEGIN {
  srand(11035)
  print "time,station,tl_mittel,tlmin,tlmax,sonne,rr"
  for (d = 0; d < 120; d++) {
    m = 1 + int(d / 31); day = 1 + d % 31; if (m == 2 && day > 28) continue
    t = 2 + d / 12 + rand() * 4
    printf "2026-%02d-%02dT00:00+00:00,11035,%.1f,%.1f,%.1f,%.1f,%.1f\n", m, day, t, t - 4 - rand() * 2, t + 4 + rand() * 3, rand() * 9, (rand() < 0.3 ? rand() * 12 : 0)
  }
}' > data/reused/geosphere/klima-v2-1d_11035_2026.csv
cat > data/reused/geosphere/README.txt <<'EOF'
Daily climate data, station 11035 Wien Hohe Warte, 2026 so far.
Downloaded from the GeoSphere Austria Data Hub, https://data.hub.geosphere.at/, dataset
klima-v2-1d, on 2026-12-09. Licence CC BY 4.0. Used to relate day length and temperature
to the participants' sleep.
EOF
wait_for_verdict
