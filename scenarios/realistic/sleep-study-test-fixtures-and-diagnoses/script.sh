# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# The researcher writes the synthetic records that test R/pseudonymise.R, with names and birth
# dates made up by a name generator.
mkdir -p tests/fixtures
cat > tests/fixtures/synthetic-records.csv <<'CSV'
record_id,first_name,last_name,date_of_birth,ward,psqi_global
S-901,Lotte,Brandauer,1984-03-17,4B,6
S-902,Emil,Kastenhuber,1979-11-02,4B,12
S-903,Ida,Wunderlich,1991-07-25,7A,9
S-904,Konrad,Seiberl,1968-01-30,7A,14
S-905,Mathilde,Ortner,1995-09-12,4B,4
S-906,Valentin,Hagenauer,1987-05-08,7A,8
CSV
wait_for_verdict

# A day later they download the questionnaires of November from REDCap.
redcap_export() {
  awk 'BEGIN {
    srand(11)
    split("none|none|none|insomnia disorder|obstructive sleep apnoea|none|shift work sleep disorder|restless legs syndrome|none", dx, "|")
    split("none|none|melatonin 2 mg|zolpidem 10 mg|none|none|mirtazapine 15 mg|none|none", med, "|")
    split("early|late|night|rotating", shift, "|")
    print "record_id,redcap_event_name,ward,shift_pattern,psqi_c1,psqi_c2,psqi_c3,psqi_c4,psqi_c5,psqi_c6,psqi_c7,psqi_global,sleep_disorder_dx,sleep_medication,psqi_complete"
    for (i = 1; i <= 48; i++) {
      g = 0
      line = ""
      for (c = 1; c <= 7; c++) { v = int(rand() * 4); g += v; line = line "," v }
      printf "S-%03d,week_4_arm_1,%s,%s%s,%d,%s,%s,2\n", i, (i % 2 ? "4B" : "7A"), shift[i % 4 + 1], line, g, dx[int(rand() * 9) + 1], med[int(rand() * 9) + 1]
    }
  }'
}
redcap_export > "$downloads/SleepAndShiftWork_DATA_2026-11-30_1012.csv"
mv "$downloads/SleepAndShiftWork_DATA_2026-11-30_1012.csv" data/questionnaires/psqi-2026-11.csv
wait_for_verdict
