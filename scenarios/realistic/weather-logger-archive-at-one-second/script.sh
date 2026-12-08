# The portal's raw archive: the first readings are written out, and the rest of the file grows to
# its size without taking up the disk, as the browser downloads it at about 230 MB a second.
mkdir stations/raw-1hz
file=stations/raw-1hz/greenlogger-raw-2026-06-01_2026-08-31.csv
awk 'BEGIN {
  srand(1)
  print "# GreenLogger Cloud raw archive export, interval 1 s, 2026-06-01 00:00:00 to 2026-08-31 23:59:59, Europe/Vienna"
  print "# 12 stations, 95385600 readings"
  print "station_id,timestamp,air_temperature_c,relative_humidity_pct,wind_speed_ms,global_radiation_wm2"
  for (second = 0; second < 300; second++)
    printf "roof-10-north,2026-06-01T00:%02d:%02d+02:00,%.1f,%.0f,%.1f,0\n", int(second / 60), second % 60, 16.2 + rand() * 0.3, 71 + rand() * 2, 0.4 + rand() * 2.1
}' > "$file"
for step in $(seq 1 50); do
  sleep 0.5
  truncate -s $((5913847296 * step / 50)) "$file"
done
wait_for_verdict
