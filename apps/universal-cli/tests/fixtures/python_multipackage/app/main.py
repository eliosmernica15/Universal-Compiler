from .models import Order, Status
from .pricing import classify, describe


def summarize(order: Order) -> str:
    if classify(order.total) == "positive":
        return describe(order)
    return "empty"
