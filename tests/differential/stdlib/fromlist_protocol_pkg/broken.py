# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib
# MOLT_META: stderr=exception_signature
import fromlist_protocol_pkg as package

package.events.append(("body", "broken"))
raise package.failure
