from typing import Protocol, TypeVar


class Shape(Protocol):
    def area(self) -> int: ...

    def scaled(self, factor: int) -> int: ...


class Named(Protocol):
    def label(self) -> int: ...


class Square(Shape, Named):
    side: int

    def __init__(self, side: int) -> None:
        self.side = side

    def area(self) -> int:
        return self.side * self.side

    def scaled(self, factor: int) -> int:
        return self.side * factor

    def label(self) -> int:
        return self.side + 1


def describe(s: Shape) -> int:
    return s.area() + s.scaled(2)


def run(side: int) -> int:
    sq: Square = Square(side)
    return describe(sq)


S = TypeVar("S", bound=Shape)


def total_area(s: S) -> int:
    return s.area() + s.scaled(3)


def bounded(side: int) -> int:
    sq: Square = Square(side)
    return total_area(sq)
