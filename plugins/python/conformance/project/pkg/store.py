"""pkg.store - a method reached only through receivers a factory or a field types."""

from dataclasses import dataclass


class Store:
    """A store opened by a classmethod factory."""

    def __init__(self, root: str) -> None:
        self.root = root

    @classmethod
    def open(cls, root: str) -> "Store":
        """Build a store; the return annotation is all that types its result."""
        return cls(root)

    def read(self) -> str:
        """Called only through a receiver whose type a checker must work out."""
        return self.root


@dataclass
class Ctx:
    """A context whose annotated field holds a store."""

    store: Store
