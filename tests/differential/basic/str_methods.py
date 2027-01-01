"""Purpose: differential coverage for str methods."""


def show(label, value):
    print(label, value)


def show_err(label, func):
    try:
        func()
    except Exception as exc:
        print(label, type(exc).__name__, exc)


s = "  hello  world  there  "
show("find0", s.find("world"))
show("find1", s.find("world", 2))
show("find2", s.find("world", 2, 7))
show("find3", s.find("", 5, 7))
show("find4", s.find("x", 2, 7))
show("find5", s.find("hello", None, None))
show("find6", s.find("world", -10))
show("find7", s.find("world", -10, -1))
show("count0", s.count("l"))
show("count1", s.count("l", 3, None))
show("count2", s.count("", 2, 5))
show("count3", s.count("l", -8, -1))
show("starts0", s.startswith("hello"))
show("starts1", s.startswith(("x", "he"), 2))
show("starts2", s.startswith(("x", "he"), 2, 6))
show("starts3", s.startswith((), 2))
show("starts4", s.startswith("world", -10))
show("ends0", s.endswith("there"))
show("ends1", s.endswith(("x", "re"), None, None))
show("ends2", s.endswith("there", -5))
show("split0", s.split())
show("split1", s.split(None, 1))
show("split2", "a  b  c".split(None, 1))
show("split3", "a  b  c".split(None, 0))
show("split4", "a,b,c".split(",", 1))
show("split5", "a,b,c".split(",", -1))
show("split6", "a".split(",", 0))
show("split7", "".split())
show("split8", "".split(None, 1))
show("split9", "  ".split(None, 1))
show("split10", "abc".split(":", 1))
overlap_sep = "00"
overlap_joined = overlap_sep.join(["0", ""])
show("split_overlap", overlap_joined.split(overlap_sep))
show("rsplit_overlap", overlap_joined.rsplit(overlap_sep))
show("split_overlap_limited", overlap_joined.split(overlap_sep, 1))
show("rsplit_overlap_limited", overlap_joined.rsplit(overlap_sep, 1))
show("rsplit_overlap_negative", overlap_joined.rsplit(overlap_sep, -2))
show("partition_overlap", overlap_joined.partition(overlap_sep))
show("rpartition_overlap", overlap_joined.rpartition(overlap_sep))
show("split_many", len(("0," * 24).split(",", 20)))
show("rsplit_many", len(("0," * 24).rsplit(",", 20)))
show("bytes_rsplit_overlap", b"000".rsplit(b"00"))
show("bytearray_rsplit_overlap", bytearray(b"000").rsplit(b"00"))
show("bytes_split_many", len((b"0," * 24).split(b",", 20)))
show("bytearray_rsplit_many", len(bytearray(b"0," * 24).rsplit(b",", 20)))
words = b" word" * 24 + b"  "
show("bytes_whitespace_many", (len(words.split()), len(words.rsplit())))
show("bytes_whitespace_limited", (words.split(None, 18)[-1], words.rsplit(None, 18)[0]))
mutable_words = bytearray(words)
show("bytearray_whitespace_many", (len(mutable_words.split()), len(mutable_words.rsplit())))
show(
    "bytearray_whitespace_limited",
    (
        mutable_words.split(None, 18)[-1],
        mutable_words.rsplit(None, 18)[0],
    ),
)
show("splitlines0", "a\nb".splitlines())
show("splitlines1", "a\nb\n".splitlines())
show("splitlines2", "a\n\n".splitlines())
show("splitlines3", "a\n\n".splitlines(True))
show("splitlines4", "\n".splitlines())
show("splitlines5", "".splitlines())
show("splitlines6", "a\r\nb\r\n".splitlines())
show("splitlines7", "a\r\nb\r\n".splitlines(True))
show("splitlines8", "a\u0085b".splitlines())
show("splitlines9", "a\u2028b".splitlines())
show("splitlines10", "a\u2029b".splitlines(True))
show("splitlines11", "a\x0b\x0c".splitlines())
many_lines = "line\r\n" * 17
show("str_splitlines_many", (len(many_lines.splitlines()), many_lines.splitlines(True)[-1]))
many_bytes_lines = b"line\r\n" * 17
show(
    "bytes_splitlines_many",
    (
        len(many_bytes_lines.splitlines()),
        many_bytes_lines.splitlines(True)[-1],
    ),
)
many_mutable_lines = bytearray(many_bytes_lines)
show(
    "bytearray_splitlines_many",
    (
        len(many_mutable_lines.splitlines()),
        many_mutable_lines.splitlines(True)[-1],
    ),
)
show("partition0", "hello".partition("ll"))
show("partition1", "hello".partition("z"))
show("partition2", "hello".partition("o"))
show("rpartition0", "hello".rpartition("ll"))
show("rpartition1", "hello".rpartition("z"))
show("rpartition2", "hello".rpartition("h"))
show_err("err_partition", lambda: "hello".partition(""))
show_err("err_rpartition", lambda: "hello".rpartition(""))
show_err("err_partition_type", lambda: "hello".partition(1))
show("replace0", "ababab".replace("ab", "X", 2))
show("replace1", "abc".replace("", "-", 2))
show("replace2", "abc".replace("", "-"))
show("replace3", "xyx".replace("x", "z", 0))
show("replace_overlap", "aA".replace("A", "aa").replace("aa", "A"))
show("strip0", "  hello  ".strip())
show("strip1", "  hello  ".strip(None))
show("strip2", "--hello--".strip("-"))
show("strip3", "--hello--".strip("--"))
show("strip4", "  hello  ".strip(" h"))
show("strip5", "hello".strip(""))
show("lstrip0", "  hello  ".lstrip())
show("lstrip1", "  hello  ".lstrip(None))
show("lstrip2", "--hello--".lstrip("-"))
show("lstrip3", "--hello--".lstrip("--"))
show("lstrip4", "  hello  ".lstrip(" h"))
show("lstrip5", "hello".lstrip(""))
show("rstrip0", "  hello  ".rstrip())
show("rstrip1", "  hello  ".rstrip(None))
show("rstrip2", "--hello--".rstrip("-"))
show("rstrip3", "--hello--".rstrip("--"))
show("rstrip4", "  hello  ".rstrip(" o"))
show("rstrip5", "hello".rstrip(""))
show("join0", ",".join(["a", "b", "c"]))
show("join1", ",".join(x for x in ["a", "b"]))
show("join2", ",".join([]))
show_err("err_join", lambda: ",".join(["a", 1]))
show_err("err_starts", lambda: "abc".startswith(("a", 1)))
show_err("err_count", lambda: "abc".count("a", "1"))
show_err("err_find", lambda: "abc".find(1))
show_err("err_split", lambda: "abc".split(""))
