# The study nurse exports the screening form of the hospital's recruitment day from LimeSurvey.
cat > data/screening/screening_2026-11-28.csv <<'EOF'
participant_code,screening_date,age,sex,employer,shift_type,years_in_shift_work,meq_score,eligible
P061,2026-11-28,34,f,Klinik Ottakring,night,9,41,yes
P062,2026-11-28,52,f,Klinik Ottakring,rotating,27,55,yes
P063,2026-11-28,27,m,Klinik Ottakring,rotating,4,38,yes
P064,2026-11-28,45,f,Klinik Ottakring,night,18,47,yes
P065,2026-11-28,23,f,Klinik Ottakring,early,2,61,yes
P066,2026-11-28,39,m,Klinik Ottakring,rotating,12,44,yes
P067,2026-11-28,58,f,Klinik Ottakring,night,31,52,yes
P068,2026-11-28,31,f,Klinik Ottakring,late,6,35,yes
EOF
wait_for_verdict

# A week later the export of the logistics centre's recruitment day. Someone added two questions
# on diagnoses and medication to the form, and two apprentices took part.
cat > data/screening/screening_2026-12-05.csv <<'EOF'
participant_code,screening_date,age,sex,employer,shift_type,years_in_shift_work,meq_score,diagnosis_icd10,medication,eligible
P069,2026-12-05,16,m,Logistikzentrum Inzersdorf,late,0,49,,,yes
P070,2026-12-05,41,m,Logistikzentrum Inzersdorf,rotating,15,46,G47.33,CPAP,yes
P071,2026-12-05,17,f,Logistikzentrum Inzersdorf,early,1,58,F51.0,,yes
P072,2026-12-05,29,m,Logistikzentrum Inzersdorf,night,5,33,F32.1,sertraline 50 mg,yes
P073,2026-12-05,48,m,Logistikzentrum Inzersdorf,rotating,22,51,,,yes
P074,2026-12-05,36,f,Logistikzentrum Inzersdorf,night,8,40,G47.0,zolpidem,yes
EOF
wait_for_verdict
