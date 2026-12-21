def total(xs: list[int]) -> int:
    t: int = 0
    for x in xs:
        t = t + x
    return t


def count_pos(xs: list[int]) -> int:
    n: int = 0
    for x in xs:
        if x > 0:
            n = n + 1
    return n


def make() -> list[int]:
    return [1, 2, 3]


def word_count(words: list[str]) -> int:
    n: int = 0
    for w in words:
        n = n + 1
    return n
