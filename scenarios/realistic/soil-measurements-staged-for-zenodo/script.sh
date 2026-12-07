# The researcher writes the metadata of a new deposit for Zenodo's REST API in their editor, which
# makes the folder when it saves the file.
mkdir publish
cat > publish/zenodo-deposit.json <<'JSON'
{
  "metadata": {
    "upload_type": "dataset",
    "title": "Soil measurements of the soil microbiome survey of Lower Austria, campaign 1",
    "description": "pH, moisture and nitrogen content of the soil samples of campaign 1, one CSV file per site. Files: S01-campaign-1.csv, S02-campaign-1.csv, S03-campaign-1.csv.",
    "creators": [
      { "name": "Huber, Lena", "affiliation": "TU Wien", "orcid": "0000-0002-1825-0097" },
      { "name": "Moser, David", "affiliation": "TU Wien", "orcid": "0000-0003-0641-2257" }
    ],
    "access_right": "open",
    "license": "cc-by-4.0",
    "keywords": ["soil", "pH", "nitrogen", "Lower Austria"],
    "communities": [{ "identifier": "tuwien" }],
    "notes": "Upload with: curl -H \"Authorization: Bearer $ZENODO_TOKEN\" -X POST https://zenodo.org/api/deposit/depositions -d @zenodo-deposit.json, then PUT each file of ../data/*-campaign-1.csv to the bucket link."
  }
}
JSON
wait_for_verdict
