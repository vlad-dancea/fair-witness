# The record of the survey responses for InvenioRDM's records API, with the access of the files.
record() {
  local files="$1" access="$2"
  cat <<JSON
{
  "access": {
    "record": "public",
    "files": "$files",
    "embargo": { "active": false }
  },
  "files": {
    "enabled": true,
    "default_preview": "responses-wave-1.csv"
  },
  "metadata": {
    "resource_type": { "id": "dataset" },
    "title": "Resident survey on summer heat near green roofs in Vienna, waves 1 and 2",
    "publication_date": "2029-06-01",
    "creators": [
      {
        "person_or_org": {
          "type": "personal",
          "given_name": "Katharina",
          "family_name": "Wimmer",
          "identifiers": [{ "scheme": "orcid", "identifier": "0000-0003-4417-2290" }]
        },
        "affiliations": [{ "name": "TU Wien" }]
      }
    ],
    "description": "Pseudonymised responses of about 600 residents of buildings with green roofs and their neighbours to an online survey on summer heat at home. One CSV file per wave.$access",
    "languages": [{ "id": "deu" }],
    "subjects": [{ "subject": "urban heat" }, { "subject": "thermal comfort" }]
  }
}
JSON
}

# The researcher drafts the record in their editor, which makes the folder when it saves.
mkdir survey/deposit
record public " The files are open to everyone." > survey/deposit/record.json
wait_for_verdict

# A day later they restrict the files and add how to get them.
record restricted " The files are restricted. Researchers who sign a data use agreement get them on request from the survey team." > survey/deposit/record.json
wait_for_verdict
