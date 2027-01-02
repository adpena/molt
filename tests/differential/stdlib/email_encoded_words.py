"""Purpose: differential coverage for encoded-words in headers."""

from email.header import Header
from email.message import Message


def main():
    msg = Message()
    msg["Subject"] = Header("café", "utf-8")
    msg.set_payload("Body")
    raw = msg.as_bytes()
    print("encoded", b"=?utf-8?" in raw.lower())


if __name__ == "__main__":
    main()
