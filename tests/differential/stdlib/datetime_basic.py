"""Purpose: differential coverage for datetime basic."""

import datetime


naive = datetime.datetime(2024, 1, 2, 3, 4, 5)
aware = datetime.datetime(2024, 1, 2, 3, 4, 5, tzinfo=datetime.timezone.utc)

print(naive.isoformat())
print(aware.isoformat())
print(aware.astimezone(datetime.timezone.utc).isoformat())
print(datetime.date(2024, 1, 2).isoformat())
print(datetime.time(3, 4, 5).isoformat())


class DeltaMeta(type):
    @property
    def __name__(cls):
        raise AssertionError("timedelta repr consulted the metaclass")


class Delta(datetime.timedelta, metaclass=DeltaMeta):
    pass


for delta in (
    datetime.timedelta(),
    datetime.timedelta(microseconds=7),
    datetime.timedelta(days=-1, seconds=2, microseconds=3),
    Delta(seconds=1),
):
    print(repr(delta))

clock = datetime.time(3, 4, 5, 6)
print(hash(clock) == hash(clock.replace()))
