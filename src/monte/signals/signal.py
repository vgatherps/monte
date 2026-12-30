from __future__ import annotations

from dataclasses import dataclass, field
from types import MappingProxyType, UnionType
from typing import Any, Callable, ClassVar, Generic, Iterator, Mapping, NoReturn, Sequence, TypeVar, get_args, overload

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


class _Frozen:
    # A frozen dataclass still lets subclasses add and delete attributes.
    def __setattr__(self, name: str, value: object) -> NoReturn:
        raise AttributeError(f"{name} is read-only")

    def __delattr__(self, name: str) -> NoReturn:
        raise AttributeError(f"{name} is read-only")


@dataclass(frozen=True)
class _Node(_Frozen):
    """One entry in the serialized graph."""

    _id: ClassVar[str]
    _inputs: ClassVar[tuple[str, ...]]
    _outputs: ClassVar[dict[str, type[Signal]]] = {}
    name: str
    params: Mapping[str, Any] = field(default_factory=dict)
    _selected: tuple[_Node, str] | None = field(default=None, kw_only=True)
    _defaults: ClassVar[Mapping[str, Any]] = {}
    _instrument_fields: ClassVar[tuple[str, ...]] = ()

    def __post_init__(self) -> None:
        if self._selected is not None:
            return  # The output shares its producer's immutable params.
        params = canonicalize_payload(self.params)
        for key in self._node._instrument_fields:
            if isinstance(params.get(key), str):
                params[key] = canonical_instrument_id(params[key])
        for key, default in self._defaults.items():
            if key in params and type(params[key]) is type(default) and params[key] == default:
                del params[key]
        object.__setattr__(self, "params", _freeze(params))

    @property
    def _node(self) -> _Node:
        return self if self._selected is None else self._selected[0]

    def __getstate__(self) -> dict[str, Any]:
        # Mapping proxies cannot be pickled. Copy back to plain dictionaries.
        return {**vars(self), "params": canonicalize_payload(self.params)}

    def __setstate__(self, state: dict[str, Any]) -> None:
        self.__dict__.update(state, params=_freeze(state["params"]))

    def __bool__(self) -> NoReturn:
        raise TypeError("a Signal has no value while the graph is built; use Cond")

    def __eq__(self, other: object) -> bool:
        if type(self) is not type(other):
            return NotImplemented
        return self.id == other.id

    def __hash__(self) -> int:
        return hash((type(self), self.id))

    @property
    def id(self) -> str:
        if self._selected is not None:
            node, name = self._selected
            return f"{node.id}.{name}"
        if "_id" not in self.__dict__:
            for signal in _postorder(self, _uncached_id_inputs):
                digest = canonical_json_digest(_json_value(signal.params), 16)
                object.__setattr__(signal, "_id", f"{signal.name}:{digest}")
        return self._id

    def to_json(self) -> JsonObject:
        if self._selected is not None:
            raise TypeError("Use the selected output's id to reference it or closure() for the graph entries")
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

    def closure(self) -> list[_Node]:
        visited: set[int] = set()
        nodes: dict[str, _Node] = {}

        def inputs(node: _Node) -> Iterator[_Node]:
            return (dep._node for dep in node.dependencies() if id(dep._node) not in visited)

        for node in _postorder(self._node, inputs):
            visited.add(id(node))
            nodes.setdefault(node.id, node)
        return list(nodes.values())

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
        expanded_label = self._expanded_readable_str(label, expanded_dependencies)
        if expanded_label is not None:
            return expanded_label
        lines = [label]
        for dependency_label, dependency_lines in expanded_dependencies:
            lines.append(f"  {dependency_label}: {dependency_lines[0]}")
            lines.extend(f"  {line}" for line in dependency_lines[1:])
        return "\n".join(lines)

    def _readable_str(self) -> str:
        if not self.params:
            return self.name
        params = ", ".join(
            f"{key}={_readable_value(value)}" for key, value in self.params.items()
        )
        suffix = "" if self._selected is None else f".{self._selected[1]}"
        return f"{self.name}({params}){suffix}"

    def _expanded_readable_str(
        self,
        label: str,
        expanded_dependencies: list[tuple[str, list[str]]],
    ) -> str | None:
        return None

    def _compact_readable_str(self) -> str:
        return self._readable_str()

    def _compute_instruments(self, memo: dict[int, set[str]]) -> set[str]:
        sources = self.params
        instruments: set[str] = set()
        _collect_instruments(sources, instruments, memo)
        for key in self._node._instrument_fields:
            value = getattr(self._node, key)
            if isinstance(value, str):
                instruments.add(value)
        return instruments

    @property
    def required_instruments(self) -> set[str]:
        memo: dict[int, set[str]] = {}

        def overridden(signal: _Node) -> bool:
            # A subclass calling super() asks for the base result at the root.
            node = signal._node
            return node is not self and type(node).required_instruments is not _Node.required_instruments

        def inputs(signal: _Node) -> Iterator[_Node]:
            if not overridden(signal):
                for child in _signals_in(signal.params):
                    if id(child) not in memo:
                        yield child

        for signal in _postorder(self, inputs):
            memo[id(signal)] = (
                signal._node.required_instruments
                if overridden(signal)
                else signal._compute_instruments(memo)
            )
        return memo[id(self)]

    def instruments(self) -> set[str]:
        return self.required_instruments


class Signal(_Node):
    """One value in a signal graph."""


class _Operators:
    """Arithmetic and comparisons build number-valued Expressions."""

    def __add__(self, other: object) -> object:
        return self._binary_expression("s0+s1", other)

    def __radd__(self, other: object) -> object:
        return self._reverse_binary_expression("s0+s1", other)

    def __sub__(self, other: object) -> object:
        return self._binary_expression("s0-s1", other)

    def __rsub__(self, other: object) -> object:
        return self._reverse_binary_expression("s0-s1", other)

    def __mul__(self, other: object) -> object:
        return self._binary_expression("s0*s1", other)

    def __rmul__(self, other: object) -> object:
        return self._reverse_binary_expression("s0*s1", other)

    def __truediv__(self, other: object) -> object:
        return self._binary_expression("s0/s1", other)

    def __rtruediv__(self, other: object) -> object:
        return self._reverse_binary_expression("s0/s1", other)

    def __pow__(self, other: object, modulo: object | None = None) -> object:
        if modulo is not None:
            return NotImplemented
        return self._binary_expression("pow(s0,s1)", other)

    def __rpow__(self, other: object) -> object:
        return self._reverse_binary_expression("pow(s0,s1)", other)

    def __neg__(self) -> "Signal":
        from .component import Expression

        return Expression("-s0", [self])

    def __abs__(self) -> "Signal":
        from .component import Expression

        return Expression("abs(s0)", [self])

    def __lt__(self, other: object) -> object:
        return self._binary_expression("s0<s1", other)

    def __le__(self, other: object) -> object:
        return self._binary_expression("s0<=s1", other)

    def __gt__(self, other: object) -> object:
        return self._binary_expression("s0>s1", other)

    def __ge__(self, other: object) -> object:
        return self._binary_expression("s0>=s1", other)

    def _binary_expression(self, expression: str, other: object) -> object:
        other_signal = self._coerce_operand(other)
        if other_signal is None:
            return NotImplemented
        from .component import Expression

        return Expression(expression, [self, other_signal])

    def _reverse_binary_expression(self, expression: str, other: object) -> object:
        other_signal = self._coerce_operand(other)
        if other_signal is None:
            return NotImplemented
        from .component import Expression

        return Expression(expression, [other_signal, self])

    @staticmethod
    def _coerce_operand(value: object) -> "Signal | None":
        if isinstance(value, Signal):
            return value
        if isinstance(value, int | float) and not isinstance(value, bool):
            from .component import Constant

            return Constant(value)
        return None


class Number(_Operators, Signal):
    """A floating-point output."""


class Integer(_Operators, Signal):
    """An exact integer output."""


class Text(Signal):
    """A text output, such as a transaction hash."""


Numeric = Number | Integer
Column = Numeric | Text
NumberInput = Numeric | int | float

_T = TypeVar("_T", bound=_Node)
_V = TypeVar("_V")
_S = TypeVar("_S", bound=Signal)


class Param(Generic[_V]):
    def __set_name__(self, owner: type[_Node], name: str) -> None:
        self.name = name

    def __set__(self, node: _Node, value: NoReturn) -> NoReturn:
        raise AttributeError(f"{self.name} is read-only")

    @overload
    def __get__(self, node: None, owner: type) -> Param[_V]: ...
    @overload
    def __get__(self, node: _Node, owner: type) -> _V: ...

    def __get__(self, node: _Node | None, owner: type) -> _V | Param[_V]:
        return self if node is None else self._value(node)

    def _value(self, node: _Node) -> _V:
        return node.params[self.name] if self.name in node.params else node._defaults[self.name]


class Output(Param[_S]):
    def __init__(self, kind: type[_S]) -> None:
        self.kind = kind

    def __set_name__(self, owner: type[_Node], name: str) -> None:
        super().__set_name__(owner, name)
        if "_outputs" not in vars(owner):
            owner._outputs = owner._outputs.copy()
        owner._outputs[name] = self.kind

    def _value(self, node: _Node) -> _S:
        return self.kind(node.name, node.params, _selected=(node, self.name))


def require(field: str, value: object, expected: type[_T] | UnionType) -> _T:
    if isinstance(value, expected):
        return value
    if isinstance(value, _Node) and value._outputs:
        choices = ", ".join(f".{name}" for name in value._outputs)
        raise TypeError(f"{field} needs one output of {value.name}: {choices}")
    want = " or ".join(cls.__name__ for cls in get_args(expected) or (expected,))
    actual = type(value).__name__
    if isinstance(value, Signal) and value.name != actual:
        actual = f"{value.name} ({actual})"
    raise TypeError(f"{field} must be a {want}, got {actual}")


def _numeric(field: str, value: object) -> Numeric:
    if isinstance(value, int | float) and not isinstance(value, bool):
        from .component import Constant

        return Constant(value)
    return require(field, value, Numeric)


def _input(field: str, value: object, expected: type[_T]) -> _T:
    if expected is not Number:
        return require(field, value, expected)
    number = _numeric(field, value)
    if isinstance(number, Integer):
        from .generated import ToNumber

        return ToNumber(number)
    return number


def _variant(variants: dict[type[Signal], type[Signal]], **inputs: object) -> type[Signal]:
    if missing := [name for name, value in inputs.items() if value is None]:
        raise TypeError(f"missing required input: {', '.join(missing)}")
    for kind, variant in variants.items():
        if all(isinstance(value, kind) for value in inputs.values()):
            return variant
    if Number in variants and all(isinstance(value, NumberInput) for value in inputs.values()):
        return variants[Number]
    actual = ", ".join(f"{name}={type(value).__name__}" for name, value in inputs.items())
    allowed = " or ".join(kind.__name__ for kind in variants)
    raise TypeError(f"{actual} must have a common type: {allowed}")


def _signal_list(field: str, values: Sequence[object], expected: type[_T]) -> tuple[_T, ...]:
    if isinstance(values, Mapping | str | bytes | bytearray):
        raise TypeError(f"{field} must be a sequence of Signals")
    return tuple(_input(f"{field}[{i}]", value, expected) for i, value in enumerate(values))


def _require_signal(field: str, value: object) -> None:
    if not isinstance(value, Signal):
        raise TypeError(f"{field} must be a Signal, got {type(value).__name__}")


def _require_optional_signal(field: str, value: object) -> None:
    if value is not None and not isinstance(value, Signal):
        raise TypeError(f"{field} must be a Signal or None, got {type(value).__name__}")


def _readable_value(value: Any) -> str:
    if isinstance(value, Signal):
        return value.name if value._selected is None else f"{value.name}.{value._selected[1]}"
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


def _labeled_signal_dependencies(signal: Signal) -> list[tuple[str, Signal]]:
    dependencies: list[tuple[str, Signal]] = []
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
    dependencies: list[tuple[str, Signal]],
) -> None:
    if isinstance(value, Signal):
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


def _postorder(
    root: _Node, inputs: Callable[[_Node], Iterator[_Node]]
) -> Iterator[_Node]:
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


def _uncached_id_inputs(signal: _Node) -> Iterator[_Node]:
    for child in _signals_in(signal.params):
        node = child._node
        if type(node).id is _Node.id and "_id" not in node.__dict__:
            yield node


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


__all__ = ["Column", "Integer", "JsonObject", "Number", "NumberInput", "Numeric", "Output", "Param", "Signal", "Text"]
