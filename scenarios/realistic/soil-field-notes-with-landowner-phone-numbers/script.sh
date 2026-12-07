# Stands in for the browser's Downloads folder, outside the project.
downloads=$(mktemp -d)
trap 'rm -r "$downloads"' EXIT

# The researcher writes the project's README in their editor and saves it once.
cat > README.md <<'MD'
# Soil microbiome survey of Lower Austria

Soil samples from 40 sites, measured for pH, moisture and nitrogen and sequenced for their 16S
rRNA genes. Funded from March 2026 to February 2028.

## Team

| Name | Role | Email | ORCID |
|---|---|---|---|
| Lena Huber | Principal investigator | lena.huber@example.org | 0000-0002-1825-0097 |
| David Moser | Doctoral researcher, field work | david.moser@example.org | 0000-0003-0641-2257 |
| Aylin Demir | Lab technician | aylin.demir@example.org | |

## Folders

- `data/`: one CSV file per site and campaign, and `sites.csv` with the coordinates of the sites
- `reads/`: the sequencing runs as delivered by the facility
- `analysis/`: R and Python code
MD
wait_for_verdict

# They export the sampling sites from QGIS as CSV, which lands in Downloads, and move the file into
# the project.
awk 'BEGIN {
  srand(40)
  split("arable grassland arable vineyard forest arable grassland", use, " ")
  print "site,latitude,longitude,elevation_m,land_use"
  for (i = 1; i <= 40; i++)
    printf "S%02d,%.5f,%.5f,%d,%s\n", i, 47.95 + rand() * 0.75, 15.10 + rand() * 1.80, 180 + int(rand() * 520), use[i % 7 + 1]
}' > "$downloads/sites.csv"
mv "$downloads/sites.csv" data/sites.csv
wait_for_verdict

# A day later they download the field notes of campaign 2 from KoBoToolbox, where the field team
# filled in a form at each site, and move them into the project.
awk 'BEGIN {
  srand(2)
  split("Johann Gruber|Maria Hofbauer|Leopold Wimmer|Theresia Schmid|Franz Riegler|Anton Haas|Gertrude Pichler|Josef Bauer", owner, "|")
  split("brown|dark brown|reddish brown|grey brown", colour, "|")
  split("sunny|overcast|light rain|after rain", weather, "|")
  print "start;end;today;site;sample_count;soil_colour;weather;access_notes;_id;_uuid;_submission_time;_submitted_by"
  for (i = 1; i <= 40; i++) {
    if (i == 12 || i == 31) continue
    day = 6 + int((i - 1) / 5)
    hour = 8 + (i % 5) * 2
    note = ""
    if (i % 3 == 0) {
      o = owner[(i / 3) % 8 + 1]
      phone = sprintf("0664 %03d %04d", 100 + int(rand() * 900), int(rand() * 10000))
      if (i % 2) note = sprintf("Landowner %s (%s) wants a call the day before, gate key under the stone by the shed", o, phone)
      else note = sprintf("Call %s on %s before entering, the field is fenced for cattle", o, phone)
    } else if (i % 7 == 0) note = "Track flooded, park at the chapel and walk 300 m"
    printf "2026-10-%02dT%02d:04:11.402+02:00;2026-10-%02dT%02d:41:57.118+02:00;2026-10-%02d;S%02d;6;%s;%s;%s;%d;%08x-%04x-4%03x-a%03x-%012x;2026-10-%02dT%02d:52:03;fieldteam\n", day, hour, day, hour, day, i, colour[i % 4 + 1], weather[i % 4 + 1], note, 318840000 + i, int(rand() * 4294967295), int(rand() * 65535), int(rand() * 4095), int(rand() * 4095), int(rand() * 281474976710655), day, hour
  }
}' > "$downloads/Field_notes_campaign_2_-_all_versions_-_labels_-_2026-10-17-09-14-52.csv"
mv "$downloads/Field_notes_campaign_2_-_all_versions_-_labels_-_2026-10-17-09-14-52.csv" data/field-notes-campaign-2.csv
wait_for_verdict
