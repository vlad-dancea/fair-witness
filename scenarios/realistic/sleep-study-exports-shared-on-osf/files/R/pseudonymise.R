# Replaces the names in a REDCap export with the study codes of the paper code list, which the
# study nurse types in at the department and never saves.
pseudonymise <- function(records, codes) {
  merged <- merge(records, codes, by = c("first_name", "last_name"))
  merged[, setdiff(names(merged), c("first_name", "last_name", "date_of_birth"))]
}
