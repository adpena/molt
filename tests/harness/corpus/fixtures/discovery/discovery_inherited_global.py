"""An assignment to a global in a class cannot hide an inherited method."""
class Base:
    def run(self):
        from discovery_star_pkg.leaf import answer

        return answer()


class Child(Base):
    global run
    run = 1


print(Child().run(), run)
