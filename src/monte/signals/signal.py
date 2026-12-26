from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Callable, ClassVar, Iterator, Mapping, Sequence

from monte.market_data.venue_names import canonical_instrument_id, canonicalize_payload
from monte._hashing import canonical_json_digest

JsonObject = dict[str, Any]


def _json_value(value: Any, *, signal_refs: bool = True) -> Any:
    if isinstance(value, SignalBase):
        return value.id if signal_refs else value.to_json()
    if isinstance(value, Mapping):
        return {
            str(key): _json_value(item, signal_refs=signal_refs)
            for key, item in value.items()
        }
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return [_json_value(item, signal_refs=signal_refs) for item in value]
    return value


@dataclass(frozen=True)
class SignalBase:
    """Identity and dependency traversal shared by all signal values."""

    name: str
    params: Mapping[str, Any] = field(default_factory=dict)
    __signal_id: ClassVar[str]
    _defaults: ClassVar[Mapping[str, Any]] = {}
    _instrument_fields: ClassVar[tuple[str, ...]] = ()

    def __post_init__(self) -> None:
        # A renamed venue's old name (`KURU.MONUSDC`) is stored as its current
        # one, so either name gives the same SignalBase and the same ID.
        params = canonicalize_payload(dict(self.params))
        for key in self._instrument_fields:
            if isinstance(params.get(key), str):
                params[key] = canonical_instrument_id(params[key])
        object.__setattr__(self, "params", params)

    @property
    def id(self) -> str:
        if "_SignalBase__signal_id" not in self.__dict__:
            for signal in _postorder(self, _uncached_id_inputs):
                digest = canonical_json_digest(_json_value(signal.params), 16)
                object.__setattr__(signal, "_SignalBase__signal_id", f"{signal.name}:{digest}")
        return self.__signal_id

    def to_json(self) -> JsonObject:
        return {
            "id": self.id,
            "type": self.name,
            **_json_value(self.params, signal_refs=True),
        }

    def dependencies(self) -> list["SignalBase"]:
        deps: dict[str, SignalBase] = {}
        visited: set[int] = set()
        for child in _signals_in(self.params):
            key = id(child)
            if key not in visited:
                visited.add(key)
                deps.setdefault(child.id, child)
        return list(deps.values())

    def closure(self) -> list["SignalBase"]:
        # Distinct objects with the same ID can override dependencies differently.
        visited: dict[int, SignalBase] = {}
        signals: dict[str, SignalBase] = {}

        def inputs(signal: SignalBase) -> Iterator[SignalBase]:
            return (dep for dep in signal.dependencies() if id(dep) not in visited)

        for signal in _postorder(self, inputs):
            visited[id(signal)] = signal
            signals.setdefault(signal.id, signal)
        return list(signals.values())

    def readable_str(self, expand: bool = False) -> str:
        label = self._readable_str()
        if not expand:
            return label
        expanded_dependencies = [
            (dependency_label, dependency.readable_str(expand=expand).splitlines())
            for dependency_label, dependency in _labeled_signal_dependencies(self)
        ]
        if self.name == "Expression" and len(expanded_dependencies) == 1:
            dependency_label, dependency_lines = expanded_dependencies[0]
            if len(dependency_lines) == 1 and label.endswith(")"):
                return f"{label[:-1]}, {dependency_label}={dependency_lines[0]})"
        if self.name == "Expression" and self.params["expression"] == "s0+s1" and len(expanded_dependencies) == 2:
            (_, first), (_, second) = expanded_dependencies
            if len(first) > 1 or len(second) > 1:
                lines = ["Expression(", *("  " + line for line in first), "  + " + second[0]]
                lines.extend("    " + line for line in second[1:])
                return "\n".join([*lines, ")"])
        if self.name == "LinearCombination":
            lines = ["LinearCombination("]
            for weight, (_, term) in zip(self.params["weights"], expanded_dependencies):
                label = f"{weight:+.6g}" if 0 < abs(weight) < 1e-6 else f"{weight:+.6f}".rstrip("0").rstrip(".")
                lines.append(f"  {label} * {term[0]}")
                lines.extend("    " + line for line in term[1:])
            return "\n".join([*lines, ")"])
        lines = [label]
        for dependency_label, dependency_lines in expanded_dependencies:
            lines.append(f"  {dependency_label}: {dependency_lines[0]}")
            lines.extend(f"  {line}" for line in dependency_lines[1:])
        return "\n".join(lines)

    def _readable_str(self) -> str:
        from .component import _readable_ref

        if self.name == "Expression":
            return f"Expression({self.params['expression']})"
        return self._param_label(_readable_ref)

    def _param_label(self, display: Callable[[Any], str]) -> str:
        params = ", ".join(
            f"{key}={len(value) if isinstance(value, list) and (key == 'trees' or len(value) > 4) else display(value)}"
            for key, value in self.params.items()
            if key not in self._defaults or value != self._defaults[key]
        )
        return f"{self.name}({params})"

    def _compact_readable_str(self) -> str:
        from .component import _compact_readable_ref

        if type(self)._readable_str is SignalBase._readable_str and self.name != "Expression":
            return self._param_label(_compact_readable_ref)
        return self._readable_str()

    def _instrument_sources(self) -> Mapping[str, Any] | Sequence[SignalBase]:
        return self.params

    def _compute_instruments(self, memo: dict[int, set[str]]) -> set[str]:
        sources = self._instrument_sources()
        if not isinstance(sources, Mapping):
            return set().union(*(memo[id(child)] for child in sources))
        instruments: set[str] = set()
        _collect_instruments(sources, instruments, memo)
        for key in self._instrument_fields:
            if isinstance(sources.get(key), str):
                instruments.add(sources[key])
        return instruments

    @property
    def required_instruments(self) -> set[str]:
        memo: dict[int, set[str]] = {}

        def overridden(signal: SignalBase) -> bool:
            # A subclass calling super() asks for the base result at the root.
            return (
                signal is not self
                and type(signal).required_instruments is not SignalBase.required_instruments
            )

        def inputs(signal: SignalBase) -> Iterator[SignalBase]:
            if not overridden(signal):
                for child in _signals_in(signal._instrument_sources()):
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


@dataclass(frozen=True)
class Signal(SignalBase):
    """Signal with a scalar output. Operators build Expression nodes."""

    def __add__(self, other: Signal | int | float) -> Signal:
        return _binary("s0+s1", self, other)

    def __radd__(self, other: Signal | int | float) -> Signal:
        return _binary("s0+s1", other, self)

    def __sub__(self, other: Signal | int | float) -> Signal:
        return _binary("s0-s1", self, other)

    def __rsub__(self, other: Signal | int | float) -> Signal:
        return _binary("s0-s1", other, self)

    def __mul__(self, other: Signal | int | float) -> Signal:
        return _binary("s0*s1", self, other)

    def __rmul__(self, other: Signal | int | float) -> Signal:
        return _binary("s0*s1", other, self)

    def __truediv__(self, other: Signal | int | float) -> Signal:
        return _binary("s0/s1", self, other)

    def __rtruediv__(self, other: Signal | int | float) -> Signal:
        return _binary("s0/s1", other, self)

    def __pow__(self, other: Signal | int | float, modulo: object | None = None) -> Signal:
        if modulo is not None:
            return NotImplemented
        return _binary("pow(s0,s1)", self, other)

    def __rpow__(self, other: Signal | int | float) -> Signal:
        return _binary("pow(s0,s1)", other, self)

    def __lt__(self, other: Signal | int | float) -> Signal:
        return _binary("s0<s1", self, other)

    def __le__(self, other: Signal | int | float) -> Signal:
        return _binary("s0<=s1", self, other)

    def __gt__(self, other: Signal | int | float) -> Signal:
        return _binary("s0>s1", self, other)

    def __ge__(self, other: Signal | int | float) -> Signal:
        return _binary("s0>=s1", self, other)

    def __neg__(self) -> Signal:
        from .generated import Expression

        return Expression("-s0", [self])

    def __abs__(self) -> Signal:
        from .generated import Expression

        return Expression("abs(s0)", [self])


def _operand(value: Signal | int | float) -> Signal:
    if isinstance(value, int | float) and not isinstance(value, bool):
        from .generated import Constant

        return Constant(value)
    if isinstance(value, Signal):
        return value
    if isinstance(value, SignalBase):
        raise TypeError(f"{value.name} is not a numeric signal")
    return NotImplemented


def _binary(expression: str, left: Signal | int | float, right: Signal | int | float) -> Signal:
    from .generated import Expression

    left, right = _operand(left), _operand(right)
    if left is NotImplemented or right is NotImplemented:
        return NotImplemented
    return Expression(expression, [left, right])


def _require_signal(field: str, value: object, expected: type[SignalBase] = Signal) -> SignalBase:
    if not isinstance(value, expected):
        if not isinstance(value, SignalBase):
            raise TypeError(f"{field} must be a Signal, got {type(value).__name__}")
        raise TypeError(f"{field} must be a {expected.__name__}, got {value.name}")
    return value


def _require_optional_signal(
    field: str, value: object, expected: type[SignalBase] = Signal
) -> SignalBase | None:
    if value is None:
        return None
    if not isinstance(value, SignalBase):
        raise TypeError(f"{field} must be a Signal or None, got {type(value).__name__}")
    return _require_signal(field, value, expected)


def _signal_list(
    signals: Sequence[SignalBase], field: str = "signals", expected: type[SignalBase] = Signal
) -> list[SignalBase]:
    if isinstance(signals, Mapping | str | bytes | bytearray):
        raise TypeError(f"{field} must be a sequence of Signals")
    result = list(signals)
    for idx, signal in enumerate(result):
        _require_signal(f"{field}[{idx}]", signal, expected)
    return result


def _postorder(
    root: SignalBase, inputs: Callable[[SignalBase], Iterator[SignalBase]]
) -> Iterator[SignalBase]:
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


def _signals_in(value: Any) -> Iterator[SignalBase]:
    if isinstance(value, SignalBase):
        yield value
    elif isinstance(value, Mapping):
        for item in value.values():
            yield from _signals_in(item)
    elif isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        for item in value:
            yield from _signals_in(item)


def _uncached_id_inputs(signal: SignalBase) -> Iterator[SignalBase]:
    for child in _signals_in(signal.params):
        if type(child).id is SignalBase.id and "_SignalBase__signal_id" not in child.__dict__:
            yield child


def _collect_instruments(
    value: Any, instruments: set[str], memo: dict[int, set[str]]
) -> None:
    if isinstance(value, SignalBase):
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


def _readable_value(value: Any) -> str:
    if isinstance(value, SignalBase):
        return value.readable_str()
    if isinstance(value, Mapping):
        items = ", ".join(
            f"{key}: {_readable_value(item)}" for key, item in value.items()
        )
        return f"{{{items}}}"
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return "[" + ", ".join(_readable_value(item) for item in value) + "]"
    if isinstance(value, str):
        return value
    return str(value)


def _labeled_signal_dependencies(signal: SignalBase) -> list[tuple[str, SignalBase]]:
    dependencies: list[tuple[str, SignalBase]] = []
    for key, value in signal.params.items():
        _collect_labeled_signal_dependencies(
            signal.name,
            str(key),
            value,
            dependencies,
        )
    return dependencies


def _collect_labeled_signal_dependencies(
    signal_name: str,
    label: str,
    value: Any,
    dependencies: list[tuple[str, SignalBase]],
) -> None:
    if isinstance(value, SignalBase):
        dependencies.append((_readable_dependency_label(label), value))
        return
    if isinstance(value, Mapping):
        parent_label = _readable_dependency_label(label)
        for key, item in value.items():
            _collect_labeled_signal_dependencies(
                signal_name,
                f"{parent_label}.{_readable_dependency_label(str(key))}",
                item,
                dependencies,
            )
        return
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        parent_label = _readable_dependency_label(label)
        for index, item in enumerate(value):
            item_label = (
                f"s{index}"
                if signal_name == "Expression" and label == "signals"
                else f"{parent_label}[{index}]"
            )
            _collect_labeled_signal_dependencies(
                signal_name,
                item_label,
                item,
                dependencies,
            )


def _readable_dependency_label(label: str) -> str:
    label = {
        "input_signal": "input",
        "snap_signal": "snap",
        "reset_signal": "reset",
        "signal_if_true": "true",
        "signal_if_false": "false",
        "observation_signal": "observation",
        "clock_signal": "clock",
        "threshold_signal": "threshold",
    }.get(label, label)
    if label.endswith("_signal"):
        return label[: -len("_signal")]
    return label


__all__ = [
    "JsonObject",
    "Signal",
    "SignalBase",
]
