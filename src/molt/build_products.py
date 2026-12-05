"""Build products bound by the publisher, for record replay and guest launch."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

from molt.durable_file_identity import StatToken
from molt.input_report import stat_token


def _record_path(value: object) -> Path:
    if not isinstance(value, str) or not value or "\0" in value:
        raise ValueError("invalid recorded path")
    path = Path(value)
    if not path.is_absolute():
        raise ValueError("recorded path is not absolute")
    return path


@dataclass(frozen=True, slots=True)
class BuildProducts:
    """The files a successful build published beside its selected output.

    ``products`` maps each result artifact role to the absolute path the
    result promises; ``consumer`` names the product a user runs. A WASM build
    publishes a family (module, linked module, deployment manifest, optimizer
    attestation); its record is current only while every member keeps the
    token the build left. Structured native builds also bind the files
    named by their result. Human-readable native builds use the selected
    output alone.
    """

    consumer: Path
    products: tuple[tuple[str, Path], ...]
    publication_tokens: tuple[tuple[Path, StatToken], ...] = ()

    @classmethod
    def from_payload(cls, value: object) -> BuildProducts:
        if not isinstance(value, dict) or set(value) not in (
            {"consumer", "products"},
            {"consumer", "products", "publication_tokens"},
        ):
            raise ValueError("invalid build products")
        raw = value["products"]
        if not isinstance(raw, dict) or not raw:
            raise ValueError("build products must name at least one file")
        products = []
        for role, path in sorted(raw.items()):
            if not isinstance(role, str) or not role:
                raise ValueError("invalid build product role")
            products.append((role, _record_path(path)))
        consumer = _record_path(value["consumer"])
        paths = {path for _role, path in products}
        if consumer not in paths:
            raise ValueError("build consumer is not one of its products")
        tokens: tuple[tuple[Path, StatToken], ...] = ()
        if "publication_tokens" in value:
            raw_tokens = value["publication_tokens"]
            if not isinstance(raw_tokens, dict):
                raise ValueError("invalid build publication tokens")
            tokens = tuple(
                sorted(
                    (_record_path(path), StatToken.from_payload(token))
                    for path, token in raw_tokens.items()
                )
            )
            if {path for path, _token in tokens} != paths:
                raise ValueError("build publication tokens do not cover its products")
        return cls(consumer, tuple(products), tokens)

    def paths(self) -> tuple[Path, ...]:
        return tuple(path for _role, path in self.products)

    def verify(self) -> None:
        """Check that every promised product still has its publication token."""
        if not self.publication_tokens:
            raise ValueError("Build products have no launch publication")
        for path, expected in self.publication_tokens:
            if stat_token(path) != expected:
                raise ValueError(f"Build product changed after publication: {path}")
