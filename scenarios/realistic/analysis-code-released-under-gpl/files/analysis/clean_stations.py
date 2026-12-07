"""Flags weather station readings outside the sensors' range."""

import pandas as pd

RANGES = {
    "air_temperature_c": (-40, 60),
    "relative_humidity_pct": (0, 100),
    "wind_speed_ms": (0, 60),
    "global_radiation_wm2": (0, 1400),
}


def flag(readings: pd.DataFrame) -> pd.DataFrame:
    readings = readings.copy()
    readings["quality"] = "ok"
    for column, (low, high) in RANGES.items():
        outside = ~readings[column].between(low, high)
        readings.loc[outside, "quality"] = f"{column} out of range"
    return readings
