"""Purpose: a frame releases its stack and locals from last to first (3.15).

CPython 3.15.2 `_PyFrame_ClearLocals` (Python/frame.c) walks from the stack
pointer down to `localsplus`: the evaluation stack top down, then the locals
from the last slot to the first. 3.12's `_PyFrame_ClearExceptCode` walked
forward. Each section below ends one kind of frame and prints its label first,
so a mismatch names the site.
"""
# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1204 expect_molt_returncode=0 expect_molt_stdout_sha256=7bee3fd7e92f07b4d5cf1345242cc9781cdd1356c2d3e6584eebce08c72b28bc


class T:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("  finalized", self.name)


def section(label):
    print(label)


section("return")


def two_locals():
    a = T("a")
    b = T("b")
    return a.name + b.name


two_locals()

section("fall-through")


def fall_through():
    a = T("a")
    b = T("b")
    a.name + b.name


fall_through()

section("parameter-then-local")


def parameter_and_local(p):
    q = T("q")
    return p.name + q.name


parameter_and_local(T("p"))

section("raise")


def raising():
    a = T("a")
    b = T("b")
    raise KeyError(a.name + b.name)


try:
    raising()
except KeyError:
    pass
print("  handler left")

section("loop-variable-at-return")


def loop_return():
    a = T("local")
    for x in [T("item")]:
        return a.name + x.name


loop_return()

section("generator-close")


def suspended():
    a = T("a")
    b = T("b")
    yield a.name + b.name


generator = suspended()
next(generator)
del generator

section("generator-exhausted")


def finishing():
    a = T("a")
    b = T("b")
    yield a.name + b.name


for _ in finishing():
    pass

section("coroutine-close")


class Pause:
    def __await__(self):
        yield


async def waiting():
    a = T("a")
    b = T("b")
    await Pause()
    return a.name + b.name


coroutine = waiting()
coroutine.send(None)
coroutine.close()
del coroutine

section("any-short")
any(x.name == "b" for x in (T("a"), T("b")))
section("any-exhausted")
any(x.name == "z" for x in (T("a"), T("b")))
section("all-exhausted")
all(x.name != "z" for x in (T("a"), T("b")))
section("sum-exhausted")
sum(len(x.name) for x in (T("a"), T("b")))
section("max-exhausted")
max(x.name for x in (T("a"), T("b")))
section("list-comprehension")
[x.name for x in (T("a"), T("b"))]
section("generator-consumer-loop")


def produce():
    a = T("ga")
    b = T("gb")
    yield a.name
    yield b.name


for _ in produce():
    pass

section("leaf-call-in-loop")


def leaf(n):
    a = T("a%d" % n)
    b = T("b%d" % n)
    return a.name + b.name


for n in range(2):
    leaf(n)

section("split-function")


def long_body(k):
    a = T("a")
    b = T("b")
    total = 0
    total = total + k * 1 + k - 0 + k * k - 0
    total = total + k * 2 + k - 1 + k * k - 1
    total = total + k * 3 + k - 2 + k * k - 2
    total = total + k * 4 + k - 3 + k * k - 3
    total = total + k * 5 + k - 4 + k * k - 4
    total = total + k * 6 + k - 5 + k * k - 0
    total = total + k * 7 + k - 6 + k * k - 1
    total = total + k * 1 + k - 7 + k * k - 2
    total = total + k * 2 + k - 8 + k * k - 3
    total = total + k * 3 + k - 9 + k * k - 4
    total = total + k * 4 + k - 10 + k * k - 0
    total = total + k * 5 + k - 11 + k * k - 1
    total = total + k * 6 + k - 12 + k * k - 2
    total = total + k * 7 + k - 13 + k * k - 3
    total = total + k * 1 + k - 14 + k * k - 4
    total = total + k * 2 + k - 15 + k * k - 0
    total = total + k * 3 + k - 16 + k * k - 1
    total = total + k * 4 + k - 17 + k * k - 2
    total = total + k * 5 + k - 18 + k * k - 3
    total = total + k * 6 + k - 19 + k * k - 4
    total = total + k * 7 + k - 20 + k * k - 0
    total = total + k * 1 + k - 21 + k * k - 1
    total = total + k * 2 + k - 22 + k * k - 2
    total = total + k * 3 + k - 23 + k * k - 3
    total = total + k * 4 + k - 24 + k * k - 4
    total = total + k * 5 + k - 25 + k * k - 0
    total = total + k * 6 + k - 26 + k * k - 1
    total = total + k * 7 + k - 27 + k * k - 2
    total = total + k * 1 + k - 28 + k * k - 3
    total = total + k * 2 + k - 29 + k * k - 4
    total = total + k * 3 + k - 30 + k * k - 0
    total = total + k * 4 + k - 31 + k * k - 1
    total = total + k * 5 + k - 32 + k * k - 2
    total = total + k * 6 + k - 33 + k * k - 3
    total = total + k * 7 + k - 34 + k * k - 4
    total = total + k * 1 + k - 35 + k * k - 0
    total = total + k * 2 + k - 36 + k * k - 1
    total = total + k * 3 + k - 37 + k * k - 2
    total = total + k * 4 + k - 38 + k * k - 3
    total = total + k * 5 + k - 39 + k * k - 4
    total = total + k * 6 + k - 40 + k * k - 0
    total = total + k * 7 + k - 41 + k * k - 1
    total = total + k * 1 + k - 42 + k * k - 2
    total = total + k * 2 + k - 43 + k * k - 3
    total = total + k * 3 + k - 44 + k * k - 4
    total = total + k * 4 + k - 45 + k * k - 0
    total = total + k * 5 + k - 46 + k * k - 1
    total = total + k * 6 + k - 47 + k * k - 2
    total = total + k * 7 + k - 48 + k * k - 3
    total = total + k * 1 + k - 49 + k * k - 4
    total = total + k * 2 + k - 50 + k * k - 0
    total = total + k * 3 + k - 51 + k * k - 1
    total = total + k * 4 + k - 52 + k * k - 2
    total = total + k * 5 + k - 53 + k * k - 3
    total = total + k * 6 + k - 54 + k * k - 4
    total = total + k * 7 + k - 55 + k * k - 0
    total = total + k * 1 + k - 56 + k * k - 1
    total = total + k * 2 + k - 57 + k * k - 2
    total = total + k * 3 + k - 58 + k * k - 3
    total = total + k * 4 + k - 59 + k * k - 4
    total = total + k * 5 + k - 60 + k * k - 0
    total = total + k * 6 + k - 61 + k * k - 1
    total = total + k * 7 + k - 62 + k * k - 2
    total = total + k * 1 + k - 63 + k * k - 3
    total = total + k * 2 + k - 64 + k * k - 4
    total = total + k * 3 + k - 65 + k * k - 0
    total = total + k * 4 + k - 66 + k * k - 1
    total = total + k * 5 + k - 67 + k * k - 2
    total = total + k * 6 + k - 68 + k * k - 3
    total = total + k * 7 + k - 69 + k * k - 4
    total = total + k * 1 + k - 70 + k * k - 0
    total = total + k * 2 + k - 71 + k * k - 1
    total = total + k * 3 + k - 72 + k * k - 2
    total = total + k * 4 + k - 73 + k * k - 3
    total = total + k * 5 + k - 74 + k * k - 4
    total = total + k * 6 + k - 75 + k * k - 0
    total = total + k * 7 + k - 76 + k * k - 1
    total = total + k * 1 + k - 77 + k * k - 2
    total = total + k * 2 + k - 78 + k * k - 3
    total = total + k * 3 + k - 79 + k * k - 4
    total = total + k * 4 + k - 80 + k * k - 0
    total = total + k * 5 + k - 81 + k * k - 1
    total = total + k * 6 + k - 82 + k * k - 2
    total = total + k * 7 + k - 83 + k * k - 3
    total = total + k * 1 + k - 84 + k * k - 4
    total = total + k * 2 + k - 85 + k * k - 0
    total = total + k * 3 + k - 86 + k * k - 1
    total = total + k * 4 + k - 87 + k * k - 2
    total = total + k * 5 + k - 88 + k * k - 3
    total = total + k * 6 + k - 89 + k * k - 4
    total = total + k * 7 + k - 90 + k * k - 0
    total = total + k * 1 + k - 91 + k * k - 1
    total = total + k * 2 + k - 92 + k * k - 2
    total = total + k * 3 + k - 93 + k * k - 3
    total = total + k * 4 + k - 94 + k * k - 4
    total = total + k * 5 + k - 95 + k * k - 0
    total = total + k * 6 + k - 96 + k * k - 1
    total = total + k * 7 + k - 97 + k * k - 2
    total = total + k * 1 + k - 98 + k * k - 3
    total = total + k * 2 + k - 99 + k * k - 4
    total = total + k * 3 + k - 100 + k * k - 0
    total = total + k * 4 + k - 101 + k * k - 1
    total = total + k * 5 + k - 102 + k * k - 2
    total = total + k * 6 + k - 103 + k * k - 3
    total = total + k * 7 + k - 104 + k * k - 4
    total = total + k * 1 + k - 105 + k * k - 0
    total = total + k * 2 + k - 106 + k * k - 1
    total = total + k * 3 + k - 107 + k * k - 2
    total = total + k * 4 + k - 108 + k * k - 3
    total = total + k * 5 + k - 109 + k * k - 4
    total = total + k * 6 + k - 110 + k * k - 0
    total = total + k * 7 + k - 111 + k * k - 1
    total = total + k * 1 + k - 112 + k * k - 2
    total = total + k * 2 + k - 113 + k * k - 3
    total = total + k * 3 + k - 114 + k * k - 4
    total = total + k * 4 + k - 115 + k * k - 0
    total = total + k * 5 + k - 116 + k * k - 1
    total = total + k * 6 + k - 117 + k * k - 2
    total = total + k * 7 + k - 118 + k * k - 3
    total = total + k * 1 + k - 119 + k * k - 4
    total = total + k * 2 + k - 120 + k * k - 0
    total = total + k * 3 + k - 121 + k * k - 1
    total = total + k * 4 + k - 122 + k * k - 2
    total = total + k * 5 + k - 123 + k * k - 3
    total = total + k * 6 + k - 124 + k * k - 4
    total = total + k * 7 + k - 125 + k * k - 0
    total = total + k * 1 + k - 126 + k * k - 1
    total = total + k * 2 + k - 127 + k * k - 2
    total = total + k * 3 + k - 128 + k * k - 3
    total = total + k * 4 + k - 129 + k * k - 4
    total = total + k * 5 + k - 130 + k * k - 0
    total = total + k * 6 + k - 131 + k * k - 1
    total = total + k * 7 + k - 132 + k * k - 2
    total = total + k * 1 + k - 133 + k * k - 3
    total = total + k * 2 + k - 134 + k * k - 4
    total = total + k * 3 + k - 135 + k * k - 0
    total = total + k * 4 + k - 136 + k * k - 1
    total = total + k * 5 + k - 137 + k * k - 2
    total = total + k * 6 + k - 138 + k * k - 3
    total = total + k * 7 + k - 139 + k * k - 4
    total = total + k * 1 + k - 140 + k * k - 0
    total = total + k * 2 + k - 141 + k * k - 1
    total = total + k * 3 + k - 142 + k * k - 2
    total = total + k * 4 + k - 143 + k * k - 3
    total = total + k * 5 + k - 144 + k * k - 4
    total = total + k * 6 + k - 145 + k * k - 0
    total = total + k * 7 + k - 146 + k * k - 1
    total = total + k * 1 + k - 147 + k * k - 2
    total = total + k * 2 + k - 148 + k * k - 3
    total = total + k * 3 + k - 149 + k * k - 4
    total = total + k * 4 + k - 150 + k * k - 0
    total = total + k * 5 + k - 151 + k * k - 1
    total = total + k * 6 + k - 152 + k * k - 2
    total = total + k * 7 + k - 153 + k * k - 3
    total = total + k * 1 + k - 154 + k * k - 4
    total = total + k * 2 + k - 155 + k * k - 0
    total = total + k * 3 + k - 156 + k * k - 1
    total = total + k * 4 + k - 157 + k * k - 2
    total = total + k * 5 + k - 158 + k * k - 3
    total = total + k * 6 + k - 159 + k * k - 4
    total = total + k * 7 + k - 160 + k * k - 0
    total = total + k * 1 + k - 161 + k * k - 1
    total = total + k * 2 + k - 162 + k * k - 2
    total = total + k * 3 + k - 163 + k * k - 3
    total = total + k * 4 + k - 164 + k * k - 4
    total = total + k * 5 + k - 165 + k * k - 0
    total = total + k * 6 + k - 166 + k * k - 1
    total = total + k * 7 + k - 167 + k * k - 2
    total = total + k * 1 + k - 168 + k * k - 3
    total = total + k * 2 + k - 169 + k * k - 4
    total = total + k * 3 + k - 170 + k * k - 0
    total = total + k * 4 + k - 171 + k * k - 1
    total = total + k * 5 + k - 172 + k * k - 2
    total = total + k * 6 + k - 173 + k * k - 3
    total = total + k * 7 + k - 174 + k * k - 4
    total = total + k * 1 + k - 175 + k * k - 0
    total = total + k * 2 + k - 176 + k * k - 1
    total = total + k * 3 + k - 177 + k * k - 2
    total = total + k * 4 + k - 178 + k * k - 3
    total = total + k * 5 + k - 179 + k * k - 4
    total = total + k * 6 + k - 180 + k * k - 0
    total = total + k * 7 + k - 181 + k * k - 1
    total = total + k * 1 + k - 182 + k * k - 2
    total = total + k * 2 + k - 183 + k * k - 3
    total = total + k * 3 + k - 184 + k * k - 4
    total = total + k * 4 + k - 185 + k * k - 0
    total = total + k * 5 + k - 186 + k * k - 1
    total = total + k * 6 + k - 187 + k * k - 2
    total = total + k * 7 + k - 188 + k * k - 3
    total = total + k * 1 + k - 189 + k * k - 4
    total = total + k * 2 + k - 190 + k * k - 0
    total = total + k * 3 + k - 191 + k * k - 1
    total = total + k * 4 + k - 192 + k * k - 2
    total = total + k * 5 + k - 193 + k * k - 3
    total = total + k * 6 + k - 194 + k * k - 4
    total = total + k * 7 + k - 195 + k * k - 0
    total = total + k * 1 + k - 196 + k * k - 1
    total = total + k * 2 + k - 197 + k * k - 2
    total = total + k * 3 + k - 198 + k * k - 3
    total = total + k * 4 + k - 199 + k * k - 4
    total = total + k * 5 + k - 200 + k * k - 0
    total = total + k * 6 + k - 201 + k * k - 1
    total = total + k * 7 + k - 202 + k * k - 2
    total = total + k * 1 + k - 203 + k * k - 3
    total = total + k * 2 + k - 204 + k * k - 4
    total = total + k * 3 + k - 205 + k * k - 0
    total = total + k * 4 + k - 206 + k * k - 1
    total = total + k * 5 + k - 207 + k * k - 2
    total = total + k * 6 + k - 208 + k * k - 3
    total = total + k * 7 + k - 209 + k * k - 4
    total = total + k * 1 + k - 210 + k * k - 0
    total = total + k * 2 + k - 211 + k * k - 1
    total = total + k * 3 + k - 212 + k * k - 2
    total = total + k * 4 + k - 213 + k * k - 3
    total = total + k * 5 + k - 214 + k * k - 4
    total = total + k * 6 + k - 215 + k * k - 0
    total = total + k * 7 + k - 216 + k * k - 1
    total = total + k * 1 + k - 217 + k * k - 2
    total = total + k * 2 + k - 218 + k * k - 3
    total = total + k * 3 + k - 219 + k * k - 4
    total = total + k * 4 + k - 220 + k * k - 0
    total = total + k * 5 + k - 221 + k * k - 1
    total = total + k * 6 + k - 222 + k * k - 2
    total = total + k * 7 + k - 223 + k * k - 3
    total = total + k * 1 + k - 224 + k * k - 4
    total = total + k * 2 + k - 225 + k * k - 0
    total = total + k * 3 + k - 226 + k * k - 1
    total = total + k * 4 + k - 227 + k * k - 2
    total = total + k * 5 + k - 228 + k * k - 3
    total = total + k * 6 + k - 229 + k * k - 4
    total = total + k * 7 + k - 230 + k * k - 0
    total = total + k * 1 + k - 231 + k * k - 1
    total = total + k * 2 + k - 232 + k * k - 2
    total = total + k * 3 + k - 233 + k * k - 3
    total = total + k * 4 + k - 234 + k * k - 4
    total = total + k * 5 + k - 235 + k * k - 0
    total = total + k * 6 + k - 236 + k * k - 1
    total = total + k * 7 + k - 237 + k * k - 2
    total = total + k * 1 + k - 238 + k * k - 3
    total = total + k * 2 + k - 239 + k * k - 4
    total = total + k * 3 + k - 240 + k * k - 0
    total = total + k * 4 + k - 241 + k * k - 1
    total = total + k * 5 + k - 242 + k * k - 2
    total = total + k * 6 + k - 243 + k * k - 3
    total = total + k * 7 + k - 244 + k * k - 4
    total = total + k * 1 + k - 245 + k * k - 0
    total = total + k * 2 + k - 246 + k * k - 1
    total = total + k * 3 + k - 247 + k * k - 2
    total = total + k * 4 + k - 248 + k * k - 3
    total = total + k * 5 + k - 249 + k * k - 4
    total = total + k * 6 + k - 250 + k * k - 0
    total = total + k * 7 + k - 251 + k * k - 1
    total = total + k * 1 + k - 252 + k * k - 2
    total = total + k * 2 + k - 253 + k * k - 3
    total = total + k * 3 + k - 254 + k * k - 4
    total = total + k * 4 + k - 255 + k * k - 0
    total = total + k * 5 + k - 256 + k * k - 1
    total = total + k * 6 + k - 257 + k * k - 2
    total = total + k * 7 + k - 258 + k * k - 3
    total = total + k * 1 + k - 259 + k * k - 4
    total = total + k * 2 + k - 260 + k * k - 0
    total = total + k * 3 + k - 261 + k * k - 1
    total = total + k * 4 + k - 262 + k * k - 2
    total = total + k * 5 + k - 263 + k * k - 3
    total = total + k * 6 + k - 264 + k * k - 4
    total = total + k * 7 + k - 265 + k * k - 0
    total = total + k * 1 + k - 266 + k * k - 1
    total = total + k * 2 + k - 267 + k * k - 2
    total = total + k * 3 + k - 268 + k * k - 3
    total = total + k * 4 + k - 269 + k * k - 4
    total = total + k * 5 + k - 270 + k * k - 0
    total = total + k * 6 + k - 271 + k * k - 1
    total = total + k * 7 + k - 272 + k * k - 2
    total = total + k * 1 + k - 273 + k * k - 3
    total = total + k * 2 + k - 274 + k * k - 4
    total = total + k * 3 + k - 275 + k * k - 0
    total = total + k * 4 + k - 276 + k * k - 1
    total = total + k * 5 + k - 277 + k * k - 2
    total = total + k * 6 + k - 278 + k * k - 3
    total = total + k * 7 + k - 279 + k * k - 4
    total = total + k * 1 + k - 280 + k * k - 0
    total = total + k * 2 + k - 281 + k * k - 1
    total = total + k * 3 + k - 282 + k * k - 2
    total = total + k * 4 + k - 283 + k * k - 3
    total = total + k * 5 + k - 284 + k * k - 4
    total = total + k * 6 + k - 285 + k * k - 0
    total = total + k * 7 + k - 286 + k * k - 1
    total = total + k * 1 + k - 287 + k * k - 2
    total = total + k * 2 + k - 288 + k * k - 3
    total = total + k * 3 + k - 289 + k * k - 4
    total = total + k * 4 + k - 290 + k * k - 0
    total = total + k * 5 + k - 291 + k * k - 1
    total = total + k * 6 + k - 292 + k * k - 2
    total = total + k * 7 + k - 293 + k * k - 3
    total = total + k * 1 + k - 294 + k * k - 4
    total = total + k * 2 + k - 295 + k * k - 0
    total = total + k * 3 + k - 296 + k * k - 1
    total = total + k * 4 + k - 297 + k * k - 2
    total = total + k * 5 + k - 298 + k * k - 3
    total = total + k * 6 + k - 299 + k * k - 4
    return total + len(a.name) + len(b.name)


long_body(1)

section("rebind")


def rebind():
    a = T("a1")
    b = T("b")
    a = T("a2")
    return a.name + b.name


rebind()

section("slot-by-first-mention")


def first_mention():
    if a_false():
        b = None
    a = T("a")
    b = T("b")
    return a.name + b.name


def a_false():
    return False


first_mention()

section("cell-after-locals")


def cell_and_local():
    c = T("cell")
    x = T("x")
    read = lambda: c.name  # noqa: E731
    return read() + x.name


cell_and_local()

section("all-short")
all(x.name != "b" for x in (T("a"), T("b")))

section("in-genexpr")
"b" in (x.name for x in (T("a"), T("b")))

section("next-then-drop")
drained = (x for x in (T("a"), T("b")))
next(drained)
next(drained)
del drained

section("for-break-genexpr")
for kept in (x for x in (T("a"), T("b"))):
    if kept.name == "b":
        break
del kept

section("for-break-generator-function")


def produce_pair():
    for x in (T("a"), T("b")):
        yield x


for kept in produce_pair():
    if kept.name == "b":
        break
del kept

section("map-early-break")
for label in map(lambda x: x.name, (T("a"), T("b"))):
    if label == "b":
        break


class Bag:
    def __init__(self, items):
        self.items = items

    def __iter__(self):
        return KeepingIterator(self)


class KeepingIterator:
    """Unlike a tuple or list iterator, keeps its sequence when exhausted."""

    def __init__(self, bag):
        self.bag = bag
        self.index = 0

    def __iter__(self):
        return self

    def __next__(self):
        if self.index >= len(self.bag.items):
            raise StopIteration
        self.index += 1
        return self.bag.items[self.index - 1]


section("keeping-iterator-exhausted")
any(x.name == "z" for x in Bag([T("a"), T("b")]))
section("keeping-iterator-short")
any(x.name == "b" for x in Bag([T("a"), T("b"), T("c")]))


class Stop(Exception):
    pass


def stop_at_b(x):
    if x.name == "b":
        raise Stop
    return x.name == "z"


section("any-raise")
try:
    any(stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")

section("all-raise")
try:
    all(not stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")

section("sum-raise")
try:
    sum(stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")


def fusable_pair():
    a = T("a")
    b = T("b")
    yield a.name
    yield b.name


def consume_fused_until(stop):
    seen = 0
    for label in fusable_pair():
        seen += 1
        if label == stop:
            break
    return seen


section("fused-early-exit")
consume_fused_until("a")
section("fused-exhausted")
consume_fused_until("z")

section("module-end")
module_a = T("ma")
module_b = T("mb")
