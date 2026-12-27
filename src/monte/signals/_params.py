from collections.abc import Iterable, Mapping, Sequence
from typing import Any
import struct
import math

from monte.market_data.venue_names import canonical_instrument_id


def number(
    field: str,
    value: int | float,
    *,
    integer: bool = False,
    min: int | float | None = None,
    gt: int | float | None = None,
    lt: int | float | None = None,
) -> int | float:
    if isinstance(value, bool) or not isinstance(value, int if integer else int | float):
        expected = "an integer" if integer else "a number"
        raise ValueError(f"{field} must be {expected}")
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError(f"{field} must be finite")
        if abs(value) < 2**53 and value.is_integer():
            value = int(value)
    if min is not None and value < min:
        raise ValueError(f"{field} must be at least {min}")
    if lt is not None and value >= lt:
        raise ValueError(f"{field} must be less than {lt}")
    if gt is not None and value <= gt:
        raise ValueError(f"{field} must be greater than {gt}")
    return value


def numbers(field: str, values: Iterable[int | float]) -> tuple[int | float, ...]:
    if isinstance(values, Mapping | str | bytes | bytearray):
        raise ValueError(f"{field} must be a sequence of numbers")
    return tuple(number(field, value) for value in values)


def instruments(field: str, values: Iterable[str]) -> tuple[str, ...]:
    if not isinstance(values, Iterable) or isinstance(values, Mapping | str | bytes | bytearray):
        raise ValueError(f"{field} must be a sequence of instrument names")
    return tuple(canonical_instrument_id(string(field, value)) for value in values)


def boolean(field: str, value: bool) -> bool:
    if not isinstance(value, bool):
        raise ValueError(f"{field} must be a bool")
    return value


def string(field: str, value: str, choices: tuple[str, ...] = ()) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{field} must be a non-empty string")
    if choices and value not in choices:
        raise ValueError(f"{field} must be one of {', '.join(choices)}")
    return value


def trees(field: str, values: Iterable[Mapping[str, Any]]) -> list[dict[str, Any]]:
    def array(name, items, kind):
        if not isinstance(items, Sequence) or isinstance(items, str | bytes | bytearray):
            raise ValueError(f"{name} must be a sequence")
        result = []
        for i, item in enumerate(items):
            entry = f"{name}[{i}]"
            if kind == "default_left":
                if not isinstance(item, int) or item not in (0, 1):
                    raise ValueError(f"{entry} must be a bool or 0/1")
                result.append(bool(item))
            elif kind == "split_conditions":
                value = number(entry, item)
                try:
                    rounded, = struct.unpack("<f", struct.pack("<f", float(value)))
                except OverflowError as exc:
                    raise ValueError(f"{entry} must be finite in f32") from exc
                if not math.isfinite(rounded):
                    raise ValueError(f"{entry} must be finite in f32")
                result.append(value)
            else:
                result.append(number(entry, item, integer=True))
        return result

    if isinstance(values, Mapping | str | bytes | bytearray):
        raise ValueError(f"{field} must be a sequence")
    keys = ("split_indices", "split_conditions", "left_children", "right_children", "default_left")
    result = []
    for i, tree in enumerate(values):
        if not isinstance(tree, Mapping):
            raise ValueError(f"{field}[{i}] must be a mapping")
        result.append({key: array(f"{field}[{i}].{key}", tree.get(key), key) for key in keys})
    return result
