class Counter:
    count: int

    def __init__(self, count: int) -> None:
        self.count = count

    def increment(self, by: int) -> int:
        self.count = self.count + by
        return self.count

    def describe(self) -> str:
        if self.count > 0:
            return "positive"
        if self.count < 0:
            return "negative"
        return "zero"


def make_and_bump(start: int, by: int) -> int:
    c: Counter = Counter(start)
    c.increment(by)
    return c.increment(by)


def describe_after(start: int, by: int) -> str:
    c: Counter = Counter(start)
    c.increment(by)
    return c.describe()
