from enum import Enum, auto


class Color(Enum):
    RED = auto()
    GREEN = auto()
    BLUE = auto()


def pick(n: int) -> Color:
    if n < 0:
        return Color.RED
    if n == 0:
        return Color.GREEN
    return Color.BLUE


def label(n: int) -> str:
    c: Color = pick(n)
    if c == Color.RED:
        return "red"
    if c == Color.GREEN:
        return "green"
    return "blue"
