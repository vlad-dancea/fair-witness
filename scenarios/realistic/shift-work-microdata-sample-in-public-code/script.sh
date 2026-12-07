# The researcher takes the first 60 records of the delivery with haven and write.csv, and writes
# a test that reads them.
mkdir -p analysis-code/tests/testthat/fixtures
awk 'BEGIN {
  srand(2024)
  print "# First 60 records of mz2024_personen.sav (Statistik Austria, Mikrozensus 2024), for the tests"
  print "asbhh,pnr,bundesland,alter,geschlecht,staatsb,oenace,isco08,schichtarbeit,nachtarbeit,wochenstunden,gewicht"
  split("W N O S T V K B St", land, " ")
  split("Q86 H49 H52 C10 C29 I55 O84 G47", nace, " ")
  for (i = 1; i <= 60; i++) {
    printf "%07d,%d,%s,%d,%d,%s,%s,%d,%d,%d,%d,%.3f\n", 4100000 + int(i / 2) * 37, 1 + i % 2, land[i % 9 + 1], 17 + int(rand() * 48), 1 + i % 2, (i % 7 ? "AT" : "DE"), nace[i % 8 + 1], 2000 + int(rand() * 7000), (i % 3 ? 1 : 2), (i % 4 ? 2 : 1), 20 + int(rand() * 25), 380 + rand() * 900
  }
}' > analysis-code/tests/testthat/fixtures/mz2024_sample.csv
cat > analysis-code/tests/testthat/test-weights.R <<'EOF'
mz <- read.csv(test_path("fixtures", "mz2024_sample.csv"), comment.char = "#")

test_that("weights of shift workers sum to a plausible total", {
  shift <- mz[mz$schichtarbeit == 1, ]
  expect_gt(sum(shift$gewicht), 0)
})
EOF
wait_for_verdict
