# The header that ActiLife writes above each CSV export.
header() {
  local epoch="$1" rate="$2"
  printf -- '------------ Data File Created By ActiGraph wGT3X-BT ActiLife v6.13.4 Firmware v1.9.2 date format d/M/yyyy at %s Hz  Filter Normal -----------\r\n' "$rate"
  printf 'Serial Number: MOS2E39190312\r\nStart Time 08:00:00\r\nStart Date 2/11/2026\r\nEpoch Period (hh:mm:ss) %s\r\nDownload Time 09:12:41\r\nDownload Date 30/11/2026\r\nCurrent Memory Address: 0\r\nCurrent Battery Voltage: 4.12     Mode = 61\r\n--------------------------------------------------\r\n' "$epoch"
}

# The minute-by-minute export of four weeks.
{
  header 00:01:00 100
  printf 'Date,Time,Axis1,Axis2,Axis3,Steps,Lux,Inclinometer Off,Inclinometer Standing,Inclinometer Sitting,Inclinometer Lying,Vector Magnitude\r\n'
  awk 'BEGIN {
    srand(17)
    for (m = 0; m < 28 * 1440; m++) {
      day = 2 + int((m + 480) / 1440); minute = (m + 480) % 1440
      asleep = (minute < 360 || minute > 1380)
      a = asleep ? int(rand() * 20) : int(rand() * 2400)
      printf "%d/%d/2026,%02d:%02d:00,%d,%d,%d,%d,%d,0,%d,%d,%d,%.2f\r\n", (day - 1) % 30 + 1, 11 + int((day - 1) / 30), int(minute / 60), minute % 60, a, int(a * 0.8), int(a * 0.6), asleep ? 0 : int(a / 30), asleep ? 0 : int(rand() * 800), asleep ? 0 : 40, asleep ? 0 : 20, asleep ? 60 : 0, sqrt(a * a * 2)
    }
  }'
} > actigraphy/S-017-60sec.csv
wait_for_verdict

# The raw export. ActiLife writes it over about half a minute, and it grows to its size here
# without taking up the disk after its first readings.
file=actigraphy/S-017-RAW.csv
{
  header 00:00:00 100
  printf 'Accelerometer X,Accelerometer Y,Accelerometer Z\r\n'
  awk 'BEGIN { srand(5); for (i = 0; i < 1200; i++) printf "%.3f,%.3f,%.3f\r\n", 0.012 + rand() * 0.05, -0.988 + rand() * 0.03, 0.105 + rand() * 0.04 }'
} > "$file"
for step in $(seq 1 30); do
  sleep 1
  truncate -s $((7318921216 * step / 30)) "$file"
done
wait_for_verdict
