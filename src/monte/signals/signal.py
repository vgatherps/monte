from __future__ import annotations

from dataclasses import dataclass, field
from types import MappingProxyType
from typing import Any, Callable, ClassVar, Generic, Iterator, Mapping, NoReturn, Sequence, TypeVar, overload

from monte.market_data.venue_names import canonical_instrument_id, canonicalize_payload
from monte._hashing import canonical_json_digest

JsonObject = dict[str, Any]


def _json_value(value: Any) -> Any:
    if isinstance(value, Signal):
        return value.id
    if isinstance(value, Mapping):
        return {str(key): _json_value(item) for key, item in value.items()}
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return [_json_value(item) for item in value]
    return value


def _freeze(value: Any) -> Any:
    # canonicalize_payload has already copied each dict, so freeze it in place.
    if isinstance(value, dict):
        for key, item in value.items():
            value[key] = _freeze(item)
        return MappingProxyType(value)
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return tuple(_freeze(item) for item in value)
    return value


@dataclass(frozen=True)
class Signal:
    """One output of a signal graph."""

    __signal_id: ClassVar[str]
    name: str
    params: Mapping[str, Any] = field(default_factory=dict)
    _defaults: ClassVar[Mapping[str, Any]] = {}
    _instrument_fields: ClassVar[tuple[str, ...]] = ()

    def __post_init__(self) -> None:
        params = canonicalize_payload(self.params)
        for key in self._instrument_fields:
            if isinstance(params.get(key), str):
                params[key] = canonical_instrument_id(params[key])
        object.__setattr__(self, "params", _freeze(params))

    def __getstate__(self) -> dict[str, Any]:
        # Mapping proxies cannot be pickled. Copy back to plain dictionaries.
        return {**vars(self), "params": canonicalize_payload(self.params)}

    def __setstate__(self, state: dict[str, Any]) -> None:
        self.__dict__.update(state, params=_freeze(state["params"]))

    def __bool__(self) -> NoReturn:
        raise TypeError("a Signal has no value while the graph is built; use Cond")

    @property
    def id(self) -> str:
        if "_Signal__signal_id" not in self.__dict__:
            for signal in _postorder(self, _uncached_id_inputs):
                digest = canonical_json_digest(_json_value(signal.params), 16)
                object.__setattr__(signal, "_Signal__signal_id", f"{signal.name}:{digest}")
        return self.__signal_id

    def to_json(self) -> JsonObject:
        return {
            "id": self.id,
            "type": self.name,
            **_json_value(self.params),
        }

    def dependencies(self) -> list["Signal"]:
        deps: dict[str, Signal] = {}
        visited: set[int] = set()
        for child in _signals_in(self.params):
            key = id(child)
            if key not in visited:
                visited.add(key)
                deps.setdefault(child.id, child)
        return list(deps.values())

    def closure(self) -> list["Signal"]:
        # Distinct objects with the same ID can override dependencies differently.
        visited: dict[int, Signal] = {}
        signals: dict[str, Signal] = {}

        def inputs(signal: Signal) -> Iterator[Signal]:
            return (dep for dep in signal.dependencies() if id(dep) not in visited)

        for signal in _postorder(self, inputs):
            visited[id(signal)] = signal
            signals.setdefault(signal.id, signal)
        return list(signals.values())

    def readable_str(self, expand: bool = False) -> str:
        from ._labels import readable_str

        return readable_str(self, expand)

    def _compute_instruments(self, memo: dict[int, set[str]]) -> set[str]:
        sources = self.params
        instruments: set[str] = set()
        _collect_instruments(sources, instruments, memo)
        for key in self._instrument_fields:
            if isinstance(sources.get(key), str):
                instruments.add(sources[key])
        return instruments

    @property
    def required_instruments(self) -> set[str]:
        memo: dict[int, set[str]] = {}

        def overridden(signal: Signal) -> bool:
            # A subclass calling super() asks for the base result at the root.
            return (
                signal is not self
                and type(signal).required_instruments is not Signal.required_instruments
            )

        def inputs(signal: Signal) -> Iterator[Signal]:
            if not overridden(signal):
                for child in _signals_in(signal.params):
                    if id(child) not in memo:
                        yield child

        for signal in _postorder(self, inputs):
            memo[id(signal)] = (
                signal.required_instruments
                if overridden(signal)
                else signal._compute_instruments(memo)
            )
        return memo[id(self)]

    def instruments(self) -> set[str]:
        return self.required_instruments


class Number(Signal):
    """Signal with a numeric output. Operators build Expression nodes."""

    def __add__(self, other: Number | float) -> Number:
        return _binary("s0+s1", self, other)

    def __radd__(self, other: Number | float) -> Number:
        return _binary("s0+s1", other, self)

    def __sub__(self, other: Number | float) -> Number:
        return _binary("s0-s1", self, other)

    def __rsub__(self, other: Number | float) -> Number:
        return _binary("s0-s1", other, self)

    def __mul__(self, other: Number | float) -> Number:
        return _binary("s0*s1", self, other)

    def __rmul__(self, other: Number | float) -> Number:
        return _binary("s0*s1", other, self)

    def __truediv__(self, other: Number | float) -> Number:
        return _binary("s0/s1", self, other)

    def __rtruediv__(self, other: Number | float) -> Number:
        return _binary("s0/s1", other, self)

    def __pow__(self, other: Number | float, modulo: object | None = None) -> Number:
        if modulo is not None:
            return NotImplemented
        return _binary("pow(s0,s1)", self, other)

    def __rpow__(self, other: Number | float) -> Number:
        return _binary("pow(s0,s1)", other, self)

    def __lt__(self, other: Number | float) -> Number:
        return _binary("s0<s1", self, other)

    def __le__(self, other: Number | float) -> Number:
        return _binary("s0<=s1", self, other)

    def __gt__(self, other: Number | float) -> Number:
        return _binary("s0>s1", self, other)

    def __ge__(self, other: Number | float) -> Number:
        return _binary("s0>=s1", self, other)

    def __neg__(self) -> Number:
        from .generated import Expression

        return Expression("-s0", [self])

    def __abs__(self) -> Number:
        from .generated import Expression

        return Expression("abs(s0)", [self])


def _binary(expression: str, left: Number | float, right: Number | float) -> Number:
    from .generated import Expression

    if not isinstance(left, (Signal, int, float)) or not isinstance(right, (Signal, int, float)):
        return NotImplemented
    return Expression(expression, [left, right])


class Text(Signal):
    """A text output, such as a transaction hash."""


_V = TypeVar("_V")


class Param(Generic[_V]):
    def __set_name__(self, owner: type[Signal], name: str) -> None:
        self.name = name

    def __set__(self, node: Signal, value: NoReturn) -> NoReturn:
        raise AttributeError(f"{self.name} is read-only")

    @overload
    def __get__(self, node: None, owner: type) -> Param[_V]: ...
    @overload
    def __get__(self, node: Signal, owner: type) -> _V: ...

    def __get__(self, node: Signal | None, owner: type) -> _V | Param[_V]:
        return self if node is None else self._value(node)

    def _value(self, node: Signal) -> _V:
        return node.params[self.name] if self.name in node.params else node._defaults[self.name]


_T = TypeVar("_T", bound=Signal)


def require(field: str, value: object, expected: type[_T] | tuple[type[_T], ...]) -> _T:
    if isinstance(value, expected):
        return value
    want = (" or ".join(cls.__name__ for cls in expected)
            if isinstance(expected, tuple) else expected.__name__)
    actual = type(value).__name__
    if isinstance(value, Signal) and value.name != actual:
        actual = f"{value.name} ({actual})"
    raise TypeError(f"{field} must be a {want}, got {actual}")


def _input(field: str, value: object, expected: type[_T]) -> _T:
    if expected is Number and isinstance(value, int | float) and not isinstance(value, bool):
        from .generated import Constant

        value = Constant(value)
    return require(field, value, expected)


def _signal_list(field: str, values: Sequence[object], expected: type[_T]) -> tuple[_T, ...]:
    if isinstance(values, Mapping | str | bytes | bytearray):
        raise TypeError(f"{field} must be a sequence of Signals")
    return tuple(_input(f"{field}[{i}]", value, expected) for i, value in enumerate(values))


def _postorder(
    root: Signal, inputs: Callable[[Signal], Iterator[Signal]]
) -> Iterator[Signal]:
    end = object()
    stack = [(root, inputs(root))]
    path = {id(root): 0}
    while stack:
        signal, children = stack[-1]
        child = next(children, end)
        if child is end:
            stack.pop()
            del path[id(signal)]
            yield signal
            continue
        key = id(child)
        if key in path:
            cycle = [node.name for node, _ in stack[path[key]:]]
            cycle.append(child.name)
            raise ValueError(f"signal dependency cycle: {' -> '.join(cycle)}")
        path[key] = len(stack)
        stack.append((child, inputs(child)))


def _signals_in(value: Any) -> Iterator[Signal]:
    if isinstance(value, Signal):
        yield value
    elif isinstance(value, Mapping):
        for item in value.values():
            yield from _signals_in(item)
    elif isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        for item in value:
            yield from _signals_in(item)


def _uncached_id_inputs(signal: Signal) -> Iterator[Signal]:
    for child in _signals_in(signal.params):
        if type(child).id is Signal.id and "_Signal__signal_id" not in child.__dict__:
            yield child


def _collect_instruments(
    value: Any, instruments: set[str], memo: dict[int, set[str]]
) -> None:
    if isinstance(value, Signal):
        instruments.update(memo[id(value)])
    elif isinstance(value, Mapping):
        instrument = value.get("instrument")
        if isinstance(instrument, str):
            instruments.add(instrument)
        for item in value.values():
            _collect_instruments(item, instruments, memo)
    elif isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        for item in value:
            _collect_instruments(item, instruments, memo)


__all__ = ["JsonObject", "Number", "Param", "Signal", "Text"]
