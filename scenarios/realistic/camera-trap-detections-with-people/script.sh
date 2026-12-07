# Copies a day of photos from the camera trap's SD card, one at a time as a file manager does.
# Each photo starts like a camera's JPEG with Exif data and is padded to its size without taking
# up the disk.
copy_day() {
  local day="$1" first="$2" count="$3"
  mkdir -p "pollinators/cam-03/$day"
  for photo in $(seq "$first" $((first + count - 1))); do
    printf '\377\330\377\341\042\376Exif\000\000II*\000' > "pollinators/cam-03/$day/IMG_$(printf %04d "$photo").JPG"
    truncate -s $((2400000 + photo * 9137 % 600000)) "pollinators/cam-03/$day/IMG_$(printf %04d "$photo").JPG"
    sleep 0.1
  done
}

# MegaDetector's results for the photos of a day, in its batch output format. "people" lists the
# photos with a person in them.
detect() {
  local day="$1" first="$2" count="$3" people="$4"
  awk -v day="$day" -v first="$first" -v count="$count" -v people="$people" 'BEGIN {
    srand(first)
    n = split(people, person, " ")
    for (k = 1; k <= n; k++) is_person[person[k]] = 1
    print "{"
    print " \"images\": ["
    for (p = first; p < first + count; p++) {
      file = sprintf("IMG_%04d.JPG", p)
      if (p in is_person) {
        conf = 0.88 + rand() * 0.09
        detections = sprintf("{\"category\": \"2\", \"conf\": %.3f, \"bbox\": [%.4f, %.4f, %.4f, %.4f]}", conf, 0.1 + rand() * 0.4, 0.05 + rand() * 0.2, 0.2 + rand() * 0.2, 0.5 + rand() * 0.3)
      } else if (rand() < 0.7) {
        conf = 0.2 + rand() * 0.75
        detections = sprintf("{\"category\": \"1\", \"conf\": %.3f, \"bbox\": [%.4f, %.4f, %.4f, %.4f]}", conf, rand() * 0.8, rand() * 0.8, 0.03 + rand() * 0.06, 0.03 + rand() * 0.06)
      } else {
        conf = 0
        detections = ""
      }
      printf "  {\n   \"file\": \"%s\",\n   \"max_detection_conf\": %.3f,\n   \"detections\": [%s]\n  }%s\n", file, conf, detections, (p < first + count - 1 ? "," : "")
    }
    print " ],"
    print " \"detection_categories\": {\"1\": \"animal\", \"2\": \"person\", \"3\": \"vehicle\"},"
    printf " \"info\": {\"detection_completion_time\": \"%s 16:42:08\", \"format_version\": \"1.4\", \"detector\": \"md_v5a.0.0.pt\", \"detector_metadata\": {\"megadetector_version\": \"v5a.0.0\", \"typical_detection_threshold\": 0.2, \"conservative_detection_threshold\": 0.05}}\n", day
    print "}"
  }' > "pollinators/cam-03/$day/megadetector.json"
}

# The researcher copies the photos, and some time later runs MegaDetector on them.
copy_day 2026-07-14 101 16
wait_for_verdict
detect 2026-07-14 101 16 ""
wait_for_verdict

# A week later. The caretaker watered the flower bed in front of camera 3 on a hot afternoon.
copy_day 2026-07-21 213 18
wait_for_verdict
detect 2026-07-21 213 18 "219 220 221 224 225"
wait_for_verdict
