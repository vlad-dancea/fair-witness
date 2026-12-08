# The scanner mails a PDF of the forms, which the nurse saves into a new folder. A scanned PDF holds
# JPEG images in binary streams after a short text header, and is padded to its size here.
mkdir consent-forms
printf '%%PDF-1.4\n%%\342\343\317\323\n1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n3 0 obj\n<</Type/XObject/Subtype/Image/Width 2480/Height 3508/BitsPerComponent 8/ColorSpace/DeviceGray/Filter/DCTDecode/Length 398112>>\nstream\n\377\330\377\340\000\020JFIF\000\001\001\001\001,\001,\000\000' > consent-forms/signed-consent-forms-ward-4B.pdf
truncate -s 9480122 consent-forms/signed-consent-forms-ward-4B.pdf
wait_for_verdict

# Later they type the paper code list into a CSV file.
cat > consent-forms/code-list-ward-4B.csv <<'CSV'
study_code,first_name,last_name,date_of_birth,ward,consent_signed
S-001,Martina,Kogler,1983-02-14,4B,2026-10-01
S-003,Bernhard,Reiter,1976-08-29,4B,2026-10-01
S-005,Jasmina,Kovacevic,1990-12-03,4B,2026-10-02
S-007,Claudia,Leitgeb,1988-05-21,4B,2026-10-02
S-009,Nikola,Stojanovic,1994-03-09,4B,2026-10-05
S-011,Andrea,Hutter,1971-10-17,4B,2026-10-05
S-013,Sarah,Eder,1997-06-26,4B,2026-10-06
S-015,Manuel,Krenn,1985-01-11,4B,2026-10-06
CSV
wait_for_verdict
