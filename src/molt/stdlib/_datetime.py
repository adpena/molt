"""Intrinsic-backed `_datetime` compatibility wrapper."""

from datetime import (
    MAXYEAR,
    MINYEAR,
    date,
    datetime,
    datetime_CAPI,
    time,
    timedelta,
    timezone,
    tzinfo,
)


UTC = timezone.utc

__all__ = [
    "MAXYEAR",
    "MINYEAR",
    "UTC",
    "date",
    "datetime",
    "datetime_CAPI",
    "time",
    "timedelta",
    "timezone",
    "tzinfo",
]
