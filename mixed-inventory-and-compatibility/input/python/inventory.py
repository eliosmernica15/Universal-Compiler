def add(a: int, b: int) -> int:
    return a + b


def total(n: int) -> int:
    result: int = 0
    i: int = 1
    while i <= n:
        result = result + i
        i = i + 1
    return result


def greet(name: str) -> str:
    return "hello " + name


def classify(x: int) -> str:
    if x > 0:
        return "positive"
    if x < 0:
        return "negative"
    return "zero"
