# The researcher saves the Word file from the service's mail. A Word file is a ZIP archive, which
# starts like this, and is padded to the size of a transcript.
printf 'PK\003\004\024\000\006\000\010\000\000\000!\000' > interviews/transcripts/interview-06.docx
truncate -s 41378 interviews/transcripts/interview-06.docx
wait_for_verdict

# The next day they open it in LibreOffice Writer, which keeps a lock file while the document is
# open, save it as ODT a minute later and close it.
touch 'interviews/transcripts/.~lock.interview-06.docx#'
sleep 30
printf 'PK\003\004\024\000\000\010\000\000mimetypeapplication/vnd.oasis.opendocument.text' > interviews/transcripts/interview-06.odt
truncate -s 33904 interviews/transcripts/interview-06.odt
sleep 8
rm 'interviews/transcripts/.~lock.interview-06.docx#'
wait_for_verdict

# Later they delete the Word file.
rm interviews/transcripts/interview-06.docx
wait_for_verdict
