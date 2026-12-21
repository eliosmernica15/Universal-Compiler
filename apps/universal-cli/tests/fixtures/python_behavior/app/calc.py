def total_of(value: int) -> int:
    total: int = 0
    current: int = value
    while current > 0:
        total = total + current
        current = current - 1
    return total


def fib(n: int) -> int:
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)


def power(base: int, exponent: int) -> int:
    result: int = 1
    count: int = 0
    while count < exponent:
        result = result * base
        count = count + 1
    return result


def classify(total: int) -> str:
    if total > 0:
        return "positive"
    if total < 0:
        return "negative"
    return "zero"


def greet(name: str) -> str:
    return "hello " + name

