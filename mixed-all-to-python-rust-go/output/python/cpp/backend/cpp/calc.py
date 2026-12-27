from __future__ import annotations

from dataclasses import dataclass
from enum import Enum, auto


Scale: float = 2.5

def add(a: int, b: int) -> int:
    return (a + b)

def area(w: float, h: float) -> float:
    return ((w * h) * Scale)

def classify(x: int) -> int:
    if (x > 0):
        return 1
    else:
        if (x < 0):
            return -1
    return 0

def fib(n: int) -> int:
    a: int = 0
    b: int = 1
    i: int = 0
    while (i < n):
        next: int = (a + b)
        a = b
        b = next
        i = (i + 1)
    return a

def greet(name: str) -> str:
    return name

def is_big(n: int) -> int:
    return (1 if (n > 100) else 0)

def rem(a: int, b: int) -> int:
    return _universal_rem(a, b)

def run(start: int, step: int) -> int:
    return add(add(start, step), step)

def shout(name: str) -> str:
    return (name + "!")

def sum_to(n: int) -> int:
    t: int = 0
    i: int = 1
    while (i <= n):
        t = (t + i)
        i = (i + 1)
    return t

def total(n: int) -> int:
    sum: int = 0
    i: int = 1
    while (i <= n):
        sum = (sum + i)
        i = (i + 1)
    return sum


def _universal_rem(a, b):
    """Truncating remainder (JavaScript/Go `%`), operands evaluated once."""
    if b == 0:
        if isinstance(a, int) and isinstance(b, int):
            raise ZeroDivisionError("integer modulo by zero")
        return float("nan")
    r = a % b
    if r != 0 and (r < 0) != (a < 0):
        r -= b
    return r
