"""Source-owned proofs for publishing an unread callable without its body.

The candidate declarations (undecorated top-level defs whose bodies only bind
plainly) come from each module's syntax facts
(``SourceModuleNames.callable_candidates``, computed by ``molt-discovery``).
"""

from __future__ import annotations

from typing import Literal

BodyMaterializationMode = Literal["eager", "demanded"]
