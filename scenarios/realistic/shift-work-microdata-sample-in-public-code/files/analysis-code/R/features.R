sleep_efficiency <- function(minutes_asleep, minutes_in_bed) {
  stopifnot(all(minutes_in_bed > 0))
  minutes_asleep / minutes_in_bed
}

nights_under <- function(sleep_hours, limit = 5) {
  sum(sleep_hours < limit, na.rm = TRUE)
}
