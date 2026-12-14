"""Minimal multibyte codec helpers for encodings.* modules."""

from __future__ import annotations


import codecs as _py_codecs


class MultibyteCodec:
    def __init__(self, encoding: str):
        self.encoding = encoding

    def encode(self, input, errors="strict"):
        out = _py_codecs.encode(input, self.encoding, errors)
        return out, len(input)

    def decode(self, input, errors="strict"):
        out = _py_codecs.decode(input, self.encoding, errors)
        return out, len(input)


class MultibyteIncrementalEncoder:
    codec = None

    def __init__(self, errors="strict"):
        self.errors = errors

    def encode(self, input, final=False):
        del final
        if self.codec is None:
            raise LookupError("codec is not configured")
        out, _ = self.codec.encode(input, self.errors)
        return out

    def reset(self):
        return None


class MultibyteIncrementalDecoder:
    codec = None

    def __init__(self, errors="strict"):
        self.errors = errors

    def decode(self, input, final=False):
        del final
        if self.codec is None:
            raise LookupError("codec is not configured")
        out, _ = self.codec.decode(input, self.errors)
        return out

    def reset(self):
        return None


class MultibyteStreamReader:
    codec = None

    def __init__(self, stream, errors="strict"):
        self.stream = stream
        self.errors = errors

    def read(self, size=-1):
        data = self.stream.read(size)
        if self.codec is None:
            return data
        out, _ = self.codec.decode(data, self.errors)
        return out


class MultibyteStreamWriter:
    codec = None

    def __init__(self, stream, errors="strict"):
        self.stream = stream
        self.errors = errors

    def write(self, data):
        if self.codec is None:
            return self.stream.write(data)
        out, _ = self.codec.encode(data, self.errors)
        return self.stream.write(out)
