# The researcher writes the README in their editor.
cat > data/README.md <<'MD'
# Trips to school per district

`counts/` holds one CSV file per week with the number of trips to school by bike per district,
school and day, as the app's server exports them. `districts/` holds the boundaries of Graz's
districts from the city's open data portal.

| Column | Meaning |
|---|---|
| date | The school day, as YYYY-MM-DD |
| district | The district the trip started in |
| school | The school the trip ended at |
| trips | The number of trips |

## Licence

The counts are dedicated to the public domain under CC0 1.0 Universal
(https://creativecommons.org/publicdomain/zero/1.0/). You may copy, change and use them for any
purpose without asking and without naming us.
MD
wait_for_verdict
