# R's haven writes the subset as an SPSS system file of 48 MB, and the researcher writes the
# metadata that Zenodo's upload reads.
mkdir -p deposit/zenodo
printf '$FL2@(#) IBM SPSS STATISTICS 64-bit MS Windows 29.0.0.0       \002\000\000\000\006\000\000\000\001\000\000\000\000\000\000\000\377\377\377\377\000\000\000\000\000\000\000\000\000\000Y@04 Dec 2611:47:31Mikrozensus 2024 Personen                                        \000\000\000' > deposit/zenodo/mz2024_shiftworkers_subset.sav
truncate -s 48213504 deposit/zenodo/mz2024_shiftworkers_subset.sav
cat > deposit/zenodo/.zenodo.json <<'EOF'
{
  "title": "Shift workers in the Austrian labour force survey 2024",
  "description": "All records of shift and night workers from the Mikrozensus 2024 microdata of Statistics Austria, as used in Hofer et al. (2027), so that the comparison with the SHIFTSLEEP sample can be reproduced.",
  "upload_type": "dataset",
  "access_right": "open",
  "license": "cc-by-4.0",
  "creators": [{ "name": "Hofer, Lena", "affiliation": "University of Vienna" }],
  "keywords": ["shift work", "labour force survey", "Mikrozensus"]
}
EOF
wait_for_verdict
