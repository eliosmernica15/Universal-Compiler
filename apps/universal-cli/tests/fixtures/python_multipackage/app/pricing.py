from .models import Order


def total_of(value: int) -> int:
    total: int = 0
    current: int = value
    while current > 0:
        total = total + current
        current = current - 1
    return total


def classify(total: int) -> str:
    if total > 0:
        return "positive"
    return "other"


def describe(order: Order) -> str:
    return order.id
