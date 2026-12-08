# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# The city's open data portal hands out the district boundaries as GeoJSON. Each district is
# simplified here to a polygon of eight points around its centre.
awk 'BEGIN {
  split("Innere Stadt|St. Leonhard|Geidorf|Lend|Gries|Jakomini|Liebenau|St. Peter|Waltendorf|Ries|Mariatrost|Andritz|Gösting|Eggenberg|Wetzelsdorf|Straßgang|Puntigam", name, "|")
  split("47.0707 47.0719 47.0835 47.0779 47.0640 47.0597 47.0306 47.0428 47.0670 47.0817 47.0950 47.1103 47.0938 47.0699 47.0496 47.0283 47.0251", lat, " ")
  split("15.4395 15.4561 15.4433 15.4230 15.4231 15.4478 15.4495 15.4723 15.4790 15.4920 15.4945 15.4155 15.3915 15.3907 15.3920 15.3955 15.4253", lon, " ")
  print "{\"type\":\"FeatureCollection\",\"name\":\"Bezirksgrenzen_Graz\",\"crs\":{\"type\":\"name\",\"properties\":{\"name\":\"urn:ogc:def:crs:OGC:1.3:CRS84\"}},\"features\":["
  for (i = 1; i <= 17; i++) {
    printf "{\"type\":\"Feature\",\"properties\":{\"BEZNR\":%d,\"BEZNAME\":\"%s\",\"QUELLE\":\"Stadtvermessungsamt Graz\",\"LIZENZ\":\"CC BY 4.0\"},\"geometry\":{\"type\":\"Polygon\",\"coordinates\":[[", i, name[i]
    for (p = 0; p <= 8; p++) {
      a = (p % 8) * 3.14159 / 4
      printf "[%.5f,%.5f]%s", lon[i] + 0.012 * cos(a) * (1 + (p * i) % 3 * 0.1), lat[i] + 0.008 * sin(a) * (1 + (p + i) % 3 * 0.1), (p < 8 ? "," : "")
    }
    printf "]]}}%s\n", (i < 17 ? "," : "")
  }
  print "]}"
}' > "$downloads/Bezirksgrenzen_Graz.geojson"
mkdir data/districts
mv "$downloads/Bezirksgrenzen_Graz.geojson" data/districts/bezirke-graz.geojson
wait_for_verdict

# On Monday the app's server exports the trips of the week before, which the researcher saves.
counts() {
  awk -v monday="$1" 'BEGIN {
    srand(substr(monday, 9) + 0)
    split("Innere Stadt|St. Leonhard|Geidorf|Lend|Gries|Jakomini|Liebenau|St. Peter|Waltendorf|Ries|Mariatrost|Andritz|Gösting|Eggenberg|Wetzelsdorf|Straßgang|Puntigam", district, "|")
    split("BRG Kepler|BG Oeversee|BRG Petersgasse|BORG Dreierschützengasse|MS Fischerau|BG Lichtenfels", school, "|")
    print "date,district,school,trips"
    for (d = 0; d < 5; d++)
      for (s = 1; s <= 6; s++)
        for (k = 0; k < 3; k++)
          printf "%s-%02d,%s,%s,%d\n", substr(monday, 1, 7), substr(monday, 9) + d, district[(s * 3 + k * 5) % 17 + 1], school[s], 4 + int(rand() * 30)
  }'
}
counts 2026-10-05 > "$downloads/trips-per-district-2026-w41.csv"
mv "$downloads/trips-per-district-2026-w41.csv" data/counts/2026-w41.csv
wait_for_verdict

# A week later the app's developers, debugging a crash, send an export of the raw positions of the
# week, which the researcher saves into a new folder.
awk 'BEGIN {
  srand(42)
  split("BRG Kepler|BG Oeversee|BRG Petersgasse|BORG Dreierschützengasse|MS Fischerau|BG Lichtenfels", school, "|")
  print "trip_id,device_id,pupil_code,school,timestamp,lat,lon,speed_kmh,accuracy_m"
  for (t = 1; t <= 4; t++) {
    lat = 47.04 + rand() * 0.06; lon = 15.39 + rand() * 0.10
    device = sprintf("a%07x-%04x", int(rand() * 268435455), int(rand() * 65535))
    pupil = sprintf("P-%04d", 1000 + int(rand() * 9000))
    s = school[int(rand() * 6) + 1]
    for (k = 0; k < 40; k++) {
      lat += 0.00012 + rand() * 0.0001; lon += 0.00009 - rand() * 0.0002
      printf "%d,%s,%s,%s,2026-10-%02dT07:%02d:%02d+02:00,%.6f,%.6f,%.1f,%d\n", 51200 + t, device, pupil, s, 12 + t % 5, 21 + int(k * 5 / 60), (k * 5) % 60, lat, lon, 12 + rand() * 9, 3 + int(rand() * 9)
    }
  }
}' > "$downloads/trips_raw_2026-10-12_2026-10-18.csv"
mkdir data/raw
mv "$downloads/trips_raw_2026-10-12_2026-10-18.csv" data/raw/tracks-2026-w42-debug.csv
wait_for_verdict
