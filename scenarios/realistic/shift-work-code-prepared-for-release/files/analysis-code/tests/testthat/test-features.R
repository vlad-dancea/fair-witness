test_that("sleep efficiency is the share of time in bed asleep", {
  expect_equal(sleep_efficiency(420, 480), 0.875)
})

test_that("nights under the limit are counted", {
  expect_equal(nights_under(c(4.5, 6, NA, 4.9)), 2)
})
