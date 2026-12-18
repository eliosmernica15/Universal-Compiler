class Counter:
    def __init__(self, value: int) -> None:
        self.value = value

    def increment(self, amount: int) -> int:
        next_value: int = self.value + amount
        return next_value


def classify(value: int) -> str:
    if value > 0:
        return "positive"
    return "other"
