from __future__ import annotations

from dataclasses import dataclass
from enum import Enum, auto


@dataclass
class CartItem:
    label: str
    price: float
    quantity: float

def add(a: float, b: float) -> float:
    return (a + b)

def classify(x: float) -> str:
    if (x > 0):
        return "positive"
    if (x < 0):
        return "negative"
    return "zero"

def greet(name: str) -> str:
    return ("hello " + name)

def lineTotal(price: float, quantity: float) -> float:
    return (price * quantity)

def total(n: float) -> float:
    sum: float = 0
    i: float = 1
    while (i <= n):
        sum = (sum + i)
        i = (i + 1)
    return sum
