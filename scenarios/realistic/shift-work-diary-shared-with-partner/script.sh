# The researcher saves the signed agreement and writes the extract with an R script.
mkdir -p sharing/2026-12-03_Mueller_Graz
cat > sharing/2026-12-03_Mueller_Graz/DUA_signed.txt <<'EOF'
DATA USE AGREEMENT

Project: SHIFTSLEEP (Lena Hofer, University of Vienna)
Recipient: Dr. Anna Mueller, Institute of Psychology, University of Graz
Data: pseudonymised sleep diary and mood scores, participant codes only, weeks 1 to 4
Purpose: replication of the mood analysis for a joint paper

The recipient will not try to identify participants, will not pass the data on, and will
delete it after the analysis.

Signed: Anna Mueller, 2026-12-02. Lena Hofer, 2026-12-03.
EOF
awk -F, 'NR == 1 || NR % 2 == 0 { print $7 "," $8 "," $9 "," $10 "," $11 "," $12 "," $13 }' \
  data/diary/limesurvey_survey_481276_2026-11-29.csv > sharing/2026-12-03_Mueller_Graz/diary_extract.csv
wait_for_verdict
