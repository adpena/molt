"""Intrinsic-backed codec helpers with CPython-compatible surface."""

from __future__ import annotations

from _intrinsics import require_intrinsic as _require_intrinsic

_MOLT_CODECS_DECODE = _require_intrinsic("molt_codecs_decode")
_MOLT_CODECS_ENCODE = _require_intrinsic("molt_codecs_encode")
_molt_codecs_normalize_encoding = _require_intrinsic("molt_codecs_normalize_encoding")
_molt_codecs_register_error = _require_intrinsic("molt_codecs_register_error")
_molt_codecs_lookup_error = _require_intrinsic("molt_codecs_lookup_error")
_molt_codecs_bom_utf8 = _require_intrinsic("molt_codecs_bom_utf8")
_molt_codecs_bom_utf16_le = _require_intrinsic("molt_codecs_bom_utf16_le")
_molt_codecs_bom_utf16_be = _require_intrinsic("molt_codecs_bom_utf16_be")
_molt_codecs_bom_utf32_le = _require_intrinsic("molt_codecs_bom_utf32_le")
_molt_codecs_bom_utf32_be = _require_intrinsic("molt_codecs_bom_utf32_be")
_molt_inc_enc_new = _require_intrinsic("molt_codecs_incremental_encoder_new")
_molt_inc_enc_encode = _require_intrinsic("molt_codecs_incremental_encoder_encode")
_molt_inc_enc_reset = _require_intrinsic("molt_codecs_incremental_encoder_reset")
_molt_inc_enc_drop = _require_intrinsic("molt_codecs_incremental_encoder_drop")
_molt_inc_dec_new = _require_intrinsic("molt_codecs_incremental_decoder_new")
_molt_inc_dec_decode = _require_intrinsic("molt_codecs_incremental_decoder_decode")
_molt_inc_dec_reset = _require_intrinsic("molt_codecs_incremental_decoder_reset")
_molt_inc_dec_drop = _require_intrinsic("molt_codecs_incremental_decoder_drop")
_molt_stream_reader_new = _require_intrinsic("molt_codecs_stream_reader_new")
_molt_stream_reader_read = _require_intrinsic("molt_codecs_stream_reader_read")
_molt_stream_reader_readline = _require_intrinsic("molt_codecs_stream_reader_readline")
_molt_stream_reader_drop = _require_intrinsic("molt_codecs_stream_reader_drop")
_molt_charmap_build = _require_intrinsic("molt_codecs_charmap_build")
_molt_charmap_decode = _require_intrinsic("molt_codecs_charmap_decode")
_molt_charmap_encode = _require_intrinsic("molt_codecs_charmap_encode")
_molt_make_identity_dict = _require_intrinsic("molt_codecs_make_identity_dict")

__all__ = [
    "BOM",
    "BOM_BE",
    "BOM_LE",
    "BOM_UTF8",
    "BOM_UTF16",
    "BOM_UTF16_BE",
    "BOM_UTF16_LE",
    "BOM_UTF32",
    "BOM_UTF32_BE",
    "BOM_UTF32_LE",
    "BufferedIncrementalDecoder",
    "BufferedIncrementalEncoder",
    "Codec",
    "CodecInfo",
    "IncrementalDecoder",
    "IncrementalEncoder",
    "StreamReader",
    "StreamWriter",
    "ascii_decode",
    "ascii_encode",
    "charmap_build",
    "charmap_decode",
    "charmap_encode",
    "decode",
    "encode",
    "getdecoder",
    "getencoder",
    "getincrementaldecoder",
    "getincrementalencoder",
    "getreader",
    "getwriter",
    "latin_1_decode",
    "latin_1_encode",
    "lookup",
    "lookup_error",
    "make_identity_dict",
    "raw_unicode_escape_decode",
    "raw_unicode_escape_encode",
    "register",
    "register_error",
    "unicode_escape_decode",
    "unicode_escape_encode",
    "utf_16_be_decode",
    "utf_16_be_encode",
    "utf_16_decode",
    "utf_16_encode",
    "utf_16_ex_decode",
    "utf_16_le_decode",
    "utf_16_le_encode",
    "utf_32_be_decode",
    "utf_32_be_encode",
    "utf_32_decode",
    "utf_32_encode",
    "utf_32_ex_decode",
    "utf_32_le_decode",
    "utf_32_le_encode",
    "utf_7_decode",
    "utf_7_encode",
    "utf_8_decode",
    "utf_8_encode",
]

import sys as _sys

BOM_UTF8 = bytes(_molt_codecs_bom_utf8())
BOM_UTF16_LE = bytes(_molt_codecs_bom_utf16_le())
BOM_UTF16_BE = bytes(_molt_codecs_bom_utf16_be())
BOM_UTF32_LE = bytes(_molt_codecs_bom_utf32_le())
BOM_UTF32_BE = bytes(_molt_codecs_bom_utf32_be())
if _sys.byteorder == "little":
    BOM = BOM_UTF16 = BOM_UTF16_LE
    BOM_LE = BOM_UTF16_LE
    BOM_BE = BOM_UTF16_BE
    BOM_UTF32 = BOM_UTF32_LE
else:
    BOM = BOM_UTF16 = BOM_UTF16_BE
    BOM_LE = BOM_UTF16_LE
    BOM_BE = BOM_UTF16_BE
    BOM_UTF32 = BOM_UTF32_BE


def _normalize_search_name(encoding: object) -> str:
    if not isinstance(encoding, str):
        raise TypeError(f"lookup() argument must be str, not {type(encoding).__name__}")
    out: list[str] = []
    punct = False
    for ch in encoding:
        if ch.isalnum() or ch == ".":
            if punct and out:
                out.append("_")
            out.append(ch.lower())
            punct = False
        else:
            punct = True
    return "".join(out)


def _encode_with_consumed(
    obj: object, encoding: object, errors: object = "strict"
) -> tuple[object, int]:
    return _MOLT_CODECS_ENCODE(obj, encoding, errors, True)


def _decode_with_consumed(
    obj: object, encoding: object, errors: object = "strict"
) -> tuple[object, int]:
    return _MOLT_CODECS_DECODE(obj, encoding, errors, True)


class Codec:
    def encode(self, input, errors="strict"):
        raise NotImplementedError

    def decode(self, input, errors="strict"):
        raise NotImplementedError


class IncrementalEncoder:
    _encoding = "utf-8"

    def __init__(self, errors="strict"):
        self.errors = errors
        self._handle = _molt_inc_enc_new(self._encoding, errors)

    def encode(self, input, final=False):
        return _molt_inc_enc_encode(self._handle, input, final)

    def reset(self):
        _molt_inc_enc_reset(self._handle)

    def __del__(self, _drop=_molt_inc_enc_drop) -> None:
        handle = getattr(self, "_handle", None)
        if handle is None:
            return
        object.__setattr__(self, "_handle", None)
        try:
            _drop(handle)
        except Exception:
            pass


class BufferedIncrementalEncoder(IncrementalEncoder):
    pass


class IncrementalDecoder:
    _encoding = "utf-8"

    def __init__(self, errors="strict"):
        self.errors = errors
        self._handle = _molt_inc_dec_new(self._encoding, errors)

    def decode(self, input, final=False):
        return _molt_inc_dec_decode(self._handle, input, final)

    def reset(self):
        _molt_inc_dec_reset(self._handle)

    def __del__(self, _drop=_molt_inc_dec_drop) -> None:
        handle = getattr(self, "_handle", None)
        if handle is None:
            return
        object.__setattr__(self, "_handle", None)
        try:
            _drop(handle)
        except Exception:
            pass


class BufferedIncrementalDecoder(IncrementalDecoder):
    pass


class StreamWriter(Codec):
    def __init__(self, stream, errors="strict"):
        self.stream = stream
        self.errors = errors

    def write(self, obj):
        data, _consumed = self.encode(obj, self.errors)
        self.stream.write(data)

    def writelines(self, lines):
        self.write("".join(lines))

    def reset(self):
        pass

    def seek(self, offset, whence=0):
        self.stream.seek(offset, whence)
        if whence == 0 and offset == 0:
            self.reset()

    def __getattr__(self, name):
        return getattr(self.stream, name)

    def __enter__(self):
        return self

    def __exit__(self, type, value, traceback):
        self.stream.close()

    def __reduce_ex__(self, protocol):
        raise TypeError("can't serialize %s" % self.__class__.__name__)


class StreamReader(Codec):
    _encoding = "utf-8"

    def __init__(self, stream, errors="strict"):
        self.stream = stream
        self.errors = errors
        self._sr_handle = _molt_stream_reader_new(stream, self._encoding, errors)

    def read(self, size=-1):
        return _molt_stream_reader_read(self._sr_handle, size)

    def readline(self, size=None):
        return _molt_stream_reader_readline(self._sr_handle)

    def __del__(self, _drop=_molt_stream_reader_drop) -> None:
        handle = getattr(self, "_sr_handle", None)
        if handle is None:
            return
        object.__setattr__(self, "_sr_handle", None)
        try:
            _drop(handle)
        except Exception:
            pass


class CodecInfo:
    __slots__ = (
        "name",
        "encode",
        "decode",
        "incrementalencoder",
        "incrementaldecoder",
        "streamwriter",
        "streamreader",
    )

    def __init__(
        self,
        encode,
        decode,
        incrementalencoder=None,
        incrementaldecoder=None,
        streamreader=None,
        streamwriter=None,
        name: str | None = None,
    ):
        self.name = name
        self.encode = encode
        self.decode = decode
        self.incrementalencoder = incrementalencoder
        self.incrementaldecoder = incrementaldecoder
        self.streamreader = streamreader
        self.streamwriter = streamwriter

    def __iter__(self):
        yield self.encode
        yield self.decode
        yield self.incrementalencoder
        yield self.incrementaldecoder
        yield self.streamreader
        yield self.streamwriter
        yield self.name


_CODECS_CACHE: dict[str, CodecInfo] = {}
_SEARCH_FUNCTIONS: list = []


def register(search_function):
    if not callable(search_function):
        raise TypeError("argument must be callable")
    _SEARCH_FUNCTIONS.append(search_function)
    _CODECS_CACHE.clear()


def _cache_codec_info(search_name: str, info: CodecInfo) -> CodecInfo:
    _CODECS_CACHE[search_name] = info
    info_name = getattr(info, "name", None)
    if isinstance(info_name, str) and info_name:
        _CODECS_CACHE[info_name] = info
    return info


def _coerce_codec_entry(search_name: str, entry: object) -> CodecInfo:
    if isinstance(entry, CodecInfo):
        return _cache_codec_info(search_name, entry)
    if isinstance(entry, tuple) and 4 <= len(entry) <= 7:
        return _cache_codec_info(search_name, CodecInfo(*entry))
    raise TypeError("codec search functions must return 4-tuples")


def _encoding_bound_class(base: type, encoding: str) -> type:
    safe_name = "".join(ch if ch.isalnum() else "_" for ch in encoding)
    namespace: dict[str, object] = {"_encoding": encoding, "__module__": __name__}
    if base is StreamWriter:

        def encode(self, obj, errors="strict"):
            return _encode_with_consumed(obj, encoding, errors)

        namespace["encode"] = encode
    return type(f"{safe_name}_{base.__name__}", (base,), namespace)


def lookup(encoding: object) -> CodecInfo:
    # Fast path: Rust normalize+validate for known encodings (avoids
    # Python char-by-char _normalize_search_name loop).
    try:
        canonical = str(_molt_codecs_normalize_encoding(encoding))
    except (LookupError, TypeError):
        canonical = None

    if canonical is not None:
        cached = _CODECS_CACHE.get(canonical)
        if cached is not None:
            return cached
        incrementalencoder = _encoding_bound_class(IncrementalEncoder, canonical)
        incrementaldecoder = _encoding_bound_class(IncrementalDecoder, canonical)
        streamwriter = _encoding_bound_class(StreamWriter, canonical)
        streamreader = _encoding_bound_class(StreamReader, canonical)
        info = CodecInfo(
            encode=lambda obj, errors="strict", _enc=canonical: _encode_with_consumed(
                obj, _enc, errors
            ),
            decode=lambda obj, errors="strict", _enc=canonical: _decode_with_consumed(
                obj, _enc, errors
            ),
            incrementalencoder=incrementalencoder,
            incrementaldecoder=incrementaldecoder,
            streamwriter=streamwriter,
            streamreader=streamreader,
            name=canonical,
        )
        _CODECS_CACHE[canonical] = info
        return info

    # Slow path: Python normalize + custom search functions for unknown codecs.
    search_name = _normalize_search_name(encoding)
    cached = _CODECS_CACHE.get(search_name)
    if cached is not None:
        return cached

    for fn in _SEARCH_FUNCTIONS:
        entry = fn(search_name)
        if entry is None:
            continue
        return _coerce_codec_entry(search_name, entry)

    raise LookupError(f"unknown encoding: {encoding}")


def getencoder(encoding: object):
    return lookup(encoding).encode


def getdecoder(encoding: object):
    return lookup(encoding).decode


def getincrementalencoder(encoding: object):
    cls = lookup(encoding).incrementalencoder
    return cls if cls is not None else IncrementalEncoder


def getincrementaldecoder(encoding: object):
    cls = lookup(encoding).incrementaldecoder
    return cls if cls is not None else IncrementalDecoder


def getwriter(encoding: object):
    cls = lookup(encoding).streamwriter
    return cls if cls is not None else StreamWriter


def getreader(encoding: object):
    cls = lookup(encoding).streamreader
    return cls if cls is not None else StreamReader


def encode(obj: object, encoding: object = "utf-8", errors: object = "strict"):
    return _MOLT_CODECS_ENCODE(obj, encoding, errors, False)


def decode(obj: object, encoding: object = "utf-8", errors: object = "strict"):
    return _MOLT_CODECS_DECODE(obj, encoding, errors, False)


def register_error(name, error_handler):
    return _molt_codecs_register_error(name, error_handler)


def lookup_error(name):
    return _molt_codecs_lookup_error(name)


def make_identity_dict(rng):
    return _molt_make_identity_dict(list(rng))


def charmap_build(decoding_table):
    return _molt_charmap_build(decoding_table)


def charmap_decode(input, errors="strict", mapping=None):
    return _molt_charmap_decode(input, errors, mapping)


def charmap_encode(input, errors="strict", mapping=None):
    return _molt_charmap_encode(input, errors, mapping)


def ascii_encode(input, errors="strict"):
    return _encode_with_consumed(input, "ascii", errors)


def ascii_decode(input, errors="strict"):
    return _decode_with_consumed(input, "ascii", errors)


def latin_1_encode(input, errors="strict"):
    return _encode_with_consumed(input, "latin-1", errors)


def latin_1_decode(input, errors="strict"):
    return _decode_with_consumed(input, "latin-1", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_8_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_8_encode = _require_intrinsic('molt_codecs_utf_8_encode')
# END PUBLIC OBJECT molt_codecs_utf_8_encode


def utf_8_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-8", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_7_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_7_encode = _require_intrinsic('molt_codecs_utf_7_encode')
# END PUBLIC OBJECT molt_codecs_utf_7_encode


def utf_7_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-7", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_16_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_16_encode = _require_intrinsic('molt_codecs_utf_16_encode')
# END PUBLIC OBJECT molt_codecs_utf_16_encode


def utf_16_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-16", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_16_le_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_16_le_encode = _require_intrinsic('molt_codecs_utf_16_le_encode')
# END PUBLIC OBJECT molt_codecs_utf_16_le_encode


def utf_16_le_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-16-le", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_16_be_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_16_be_encode = _require_intrinsic('molt_codecs_utf_16_be_encode')
# END PUBLIC OBJECT molt_codecs_utf_16_be_encode


def utf_16_be_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-16-be", errors)


def utf_16_ex_decode(input, errors="strict", byteorder=0, final=False):
    del byteorder, final
    decoded, consumed = _decode_with_consumed(input, "utf-16", errors)
    return decoded, consumed, 0


# BEGIN PUBLIC OBJECT molt_codecs_utf_32_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_32_encode = _require_intrinsic('molt_codecs_utf_32_encode')
# END PUBLIC OBJECT molt_codecs_utf_32_encode


def utf_32_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-32", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_32_le_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_32_le_encode = _require_intrinsic('molt_codecs_utf_32_le_encode')
# END PUBLIC OBJECT molt_codecs_utf_32_le_encode


def utf_32_le_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-32-le", errors)


# BEGIN PUBLIC OBJECT molt_codecs_utf_32_be_encode
# Generated by tools/gen_intrinsics.py from public_objects.toml.
utf_32_be_encode = _require_intrinsic('molt_codecs_utf_32_be_encode')
# END PUBLIC OBJECT molt_codecs_utf_32_be_encode


def utf_32_be_decode(input, errors="strict", final=False):
    del final
    return _decode_with_consumed(input, "utf-32-be", errors)


def utf_32_ex_decode(input, errors="strict", byteorder=0, final=False):
    del byteorder, final
    decoded, consumed = _decode_with_consumed(input, "utf-32", errors)
    return decoded, consumed, 0


def raw_unicode_escape_encode(input, errors="strict"):
    return _encode_with_consumed(input, "raw-unicode-escape", errors)


def raw_unicode_escape_decode(input, errors="strict"):
    return _decode_with_consumed(input, "raw-unicode-escape", errors)


def unicode_escape_encode(input, errors="strict"):
    return _encode_with_consumed(input, "unicode-escape", errors)


def unicode_escape_decode(input, errors="strict"):
    return _decode_with_consumed(input, "unicode-escape", errors)


globals().pop("_require_intrinsic", None)
