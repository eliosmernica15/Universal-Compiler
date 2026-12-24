from models import Order


def total(order: Order) -> int:
    return order.amount
