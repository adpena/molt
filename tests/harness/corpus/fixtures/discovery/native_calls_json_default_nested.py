"""Purpose: json.dumps calls default on items of a container that default returned."""

import json


class Leaf:
    def to_json(self):
        return "leaf"


class Branch:
    def to_json(self):
        return [Leaf(), {"key": Leaf()}]


print(json.dumps(Branch(), default=lambda value: value.to_json()))
