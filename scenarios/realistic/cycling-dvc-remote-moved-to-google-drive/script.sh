# `dvc remote add -d gdrive gdrive://...` rewrites the config with the new remote as the default.
cat > .dvc/config <<'INI'
[core]
    remote = gdrive
['remote "tugraz"']
    url = ssh://dvc.tugraz.at/projects/cycling-to-school/dvc-store
    user = jpichler
['remote "gdrive"']
    url = gdrive://1x8QmZr4vTq2kLwD0aHn7cYbF3sEuP9jM/cycling-to-school
    gdrive_acknowledge_abuse = true
INI
wait_for_verdict
