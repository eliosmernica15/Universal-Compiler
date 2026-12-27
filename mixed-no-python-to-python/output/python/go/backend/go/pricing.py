from __future__ import annotations

from dataclasses import dataclass
from enum import Enum, auto


def Add(a: int, b: int) -> int:
    return (a + b)

def Classify(x: int) -> str:
    if (x > 0):
        return "positive"
    if (x < 0):
        return "negative"
    return "zero"

def Greet(name: str) -> str:
    return ("hello " + name)

def Total(n: int) -> int:
    total: int = 0
    i: int = 1
    while (i <= n):
        total = (total + i)
        i = (i + 1)
    return total
