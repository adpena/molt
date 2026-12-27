"""Purpose: a traceback shows the text of each chained exception."""

import traceback


class Cause(Exception):
    def __str__(self):
        return "cause text"


class Final(Exception):
    def __str__(self):
        return "final text"


try:
    raise Final() from Cause()
except Final as error:
    text = "".join(traceback.format_exception(error))
print("cause text" in text, "final text" in text)
