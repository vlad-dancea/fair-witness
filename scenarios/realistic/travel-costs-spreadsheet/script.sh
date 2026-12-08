# Excel keeps an owner file next to an open workbook, which fair-witness skips. Saving writes the
# workbook, a ZIP archive that starts like this, padded to its size.
printf '\025\000Katharina Wimmer' > 'admin/~$travel-costs-2026.xlsx'
sleep 20
printf 'PK\003\004\024\000\006\000\010\000\000\000!\000' > admin/travel-costs-2026.xlsx
truncate -s 18734 admin/travel-costs-2026.xlsx
sleep 15
rm 'admin/~$travel-costs-2026.xlsx'
wait_for_verdict
