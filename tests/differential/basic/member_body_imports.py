"""Purpose: a module imported only inside a member body is reached.

Each body below runs only through a class member or a module attribute: a
method of an instance, a property, an inherited method of a subclass from
another module, a method of a nested class, and a function selected as an
attribute of an imported module. Discovery must admit each body's import.
The last body imports a computed name: the literal reaches it only through a
call that dispatches by member name on a parameter.
"""

from member_body_imports_support.shapes import Derived

import member_body_imports_support.shapes as shapes


class Loader:
    def load(self, key):
        import importlib

        return importlib.import_module(f"member_body_imports_support.{key}")


def load_through(loader):
    return loader.load("plugin").NAME


class Report:
    def ratio(self):
        import fractions

        return fractions.Fraction(3, 6)

    @property
    def escaped(self):
        import html

        return html.escape("<a>")

    class Inner:
        def letters(self):
            import string

            return string.ascii_lowercase[:3]


report = Report()
print(report.ratio())
print(report.escaped)
print(Report.Inner().letters())
print(Derived().describe())
print(shapes.wrap("member bodies import modules"))
print(load_through(Loader()))
