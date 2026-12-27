from __future__ import annotations

from dataclasses import dataclass
from enum import Enum, auto



def add(a: int, b: int) -> int:
    return (a + b)

def classify(x: int) -> str:
    if (x > 0):
        return "positive"
    else:
        if (x < 0):
            return "negative"
    return "zero"

def greet(name: str) -> str:
    out: str = name
    out = (out + "!")
    return out

def total(n: int) -> int:
    sum: int = 0
    i: int = 1
    while (i <= n):
        sum = (sum + i)
        i = (i + 1)
    return sum
