# The researcher downloads the delivery from Statistics Austria's portal. The terms come first,
# then the SPSS file grows to 3.2 GB without taking up the disk.
mkdir -p data/reused/mz2024
cat > data/reused/mz2024/LIESMICH.txt <<'EOF'
Statistik Austria, Mikrozensus 2024, Personendatensatz (mz2024_personen.sav)

Ueberlassen gemaess Datenueberlassungsvertrag DUe-2026-0193 fuer das Projekt SHIFTSLEEP
(Universitaet Wien). Die Mikrodaten duerfen nur fuer dieses Projekt verwendet und nicht an
Dritte weitergegeben werden. Veroeffentlicht werden duerfen nur aggregierte Ergebnisse mit der
Quellenangabe "Statistik Austria, Mikrozensus 2024".
EOF
printf '$FL2@(#) IBM SPSS STATISTICS 64-bit MS Windows 29.0.0.0       \002\000\000\000\006\000\000\000\001\000\000\000\000\000\000\000\377\377\377\377\000\000\000\000\000\000\000\000\000\000Y@04 Dec 2611:47:31Mikrozensus 2024 Personen                                        \000\000\000' > data/reused/mz2024/mz2024_personen.sav
for step in $(seq 1 16); do
  truncate -s $((step * 200000000)) data/reused/mz2024/mz2024_personen.sav
  sleep 0.5
done
wait_for_verdict

# A week later the R script writes the first table of the paper.
cat > results/table1_shift_workers_by_sector.csv <<'EOF'
# Source: Statistik Austria, Mikrozensus 2024, own calculations. Weighted counts in thousands.
sector,shift_workers,night_workers,share_of_employed_percent
Health and social work,148.3,61.2,31.4
Transport and storage,82.7,39.5,36.0
Manufacturing,171.9,58.4,24.8
Accommodation and food,64.1,17.8,28.9
Public administration,41.6,19.3,15.2
Other sectors,118.4,33.0,7.9
All sectors,627.0,229.2,14.1
EOF
wait_for_verdict
