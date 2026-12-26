from collections.abc import Iterable, Mapping
import math


def number(
    field: str,
    value: int | float,
    *,
    integer: bool = False,
    min: int | float | None = None,
    gt: int | float | None = None,
    whole: bool = False,
    to_float: bool = False,
) -> int | float:
    if isinstance(value, bool) or not isinstance(value, int if integer else int | float):
        expected = "an integer" if integer else "a number"
        raise ValueError(f"{field} must be {expected}")
    if isinstance(value, float) and not math.isfinite(value):
        raise ValueError(f"{field} must be finite")
    if min is not None and value < min:
        raise ValueError(f"{field} must be at least {min}")
    if gt is not None and value <= gt:
        raise ValueError(f"{field} must be greater than {gt}")
    if whole and isinstance(value, float) and value.is_integer():
        return int(value)
    return float(value) if to_float else value


def numbers(field: str, values: Iterable[int | float]) -> list[int | float]:
    if isinstance(values, Mapping | str | bytes | bytearray):
        raise ValueError(f"{field} must be a sequence of numbers")
    return [number(field, value) for value in values]


def boolean(field: str, value: bool) -> bool:
    if not isinstance(value, bool):
        raise ValueError(f"{field} must be a bool")
    return value


def string(field: str, value: str, choices: tuple[str, ...] = ()) -> str:
    if not isinstance(value, str):
        raise ValueError(f"{field} must be a string")
    if choices and value not in choices:
        raise ValueError(f"{field} must be one of {', '.join(choices)}")
    return value
