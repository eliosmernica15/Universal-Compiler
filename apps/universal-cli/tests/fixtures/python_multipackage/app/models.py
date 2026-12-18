from dataclasses import dataclass
from enum import Enum, auto


class Status(Enum):
    OPEN = auto()
    CLOSED = auto()


@dataclass
class Order:
    id: str
    total: int
