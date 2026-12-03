"""Produce the stdlib source summaries from sealed release source."""

from pathlib import Path
import sys

_REPO_ROOT = Path(__file__).resolve().parents[2]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.cli.stdlib_source_summaries import encode_stdlib_source_summaries  # noqa: E402
from molt.cli.syntax_facts import SyntaxFactsProducer, SyntaxFactsTable  # noqa: E402
from molt.file_publication import atomic_write_bytes  # noqa: E402
from molt.source_root import compiler_source_root  # noqa: E402
from molt.target_python import _SUPPORTED_TARGET_PYTHON_VERSIONS  # noqa: E402
from molt.toolchain_identity import executable_content_identity  # noqa: E402


if __name__ == "__main__":
    destination, compiler_path, compiler_sha256 = sys.argv[1:]
    backend = Path(compiler_path)
    identity = executable_content_identity(
        backend, label="release stdlib summary compiler"
    )
    if identity["sha256"] != compiler_sha256:
        raise ValueError(
            "Release stdlib summary compiler differs from the bundle compiler"
        )
    root = compiler_source_root() / "src/molt/stdlib"
    atomic_write_bytes(
        Path(destination),
        encode_stdlib_source_summaries(
            dict.fromkeys(_SUPPORTED_TARGET_PYTHON_VERSIONS, root),
            syntax_facts=SyntaxFactsTable(
                lambda: SyntaxFactsProducer(backend, None, compiler_sha256)
            ),
        ),
        exclusive=True,
    )
