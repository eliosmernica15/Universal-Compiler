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


class Pair:
    left: Square
    right: Square

    def __init__(self, left: Square, right: Square) -> None:
        self.left = left
        self.right = right

    def total(self) -> int:
        return self.left.area() + self.right.area()


def pair_total(a: int, b: int) -> int:
    p: Pair = Pair(Square(a), Square(b))
    return p.total() + p.left.area()
