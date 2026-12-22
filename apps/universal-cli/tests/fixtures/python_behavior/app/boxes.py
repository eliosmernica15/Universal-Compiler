from typing import Generic, TypeVar

T = TypeVar("T")


class Box(Generic[T]):
    value: T

    def __init__(self, value: T) -> None:
        self.value = value

    def get(self) -> T:
        return self.value

    def set(self, v: T) -> int:
        self.value = v
        return 1


def identity(x: T) -> T:
    return x


def boxed_num(n: int) -> int:
    b: Box[int] = Box(n)
    b.set(n + 1)
    return identity(b.get())


def boxed_str(s: str) -> str:
    b: Box[str] = Box(s)
    b.set(s + "!")
    return b.get()
