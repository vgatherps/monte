"""Read signal_sampling --describe-signals JSON on stdin and write Python on stdout."""

import argparse
import ast
import json
from keyword import iskeyword
import sys

from . import _params
from .signal import Number


# Positional calls predate the schema's inputs-before-settings order.
_ORDER = {
    "Expression": ("expression", "signals"),
    "LinearCombination": ("weights", "signals"),
    "TreeEnsemble": ("signals", "trees", "base_margin", "link", "allow_missing", "clock"),
}

PARAMS = {
    "float": ("int | float", "number"),
    "int": ("int", "number"),
    "floats": ("Iterable[int | float]", "numbers"),
    "trees": ("Iterable[Mapping[str, Any]]", "trees"),
    "bool": ("bool", "boolean"),
    "string": ("str", "string"),
    "instrument": ("str", "string"),
    "choice": ("str", "string"),
}


def _name(name):
    if not name.isidentifier() or iskeyword(name) or name.startswith("_"):
        raise ValueError(f"Not a public Python identifier: {name!r}")
    return name


def _keys(data, *allowed):
    unknown = data.keys() - set(allowed)
    if unknown:
        raise ValueError(f"Unknown fields: {sorted(unknown)}")


def _base(kind):
    return {"number": "Number", "integer": "Integer", "text": "Text"}.get(kind, _name(kind))


def _field(field):
    name, kind = field["name"], field["type"]
    if "kind" in field:
        _keys(field, "name", "type", "kind")
        base = _base(kind)
        hint = "Number | float" if kind == "number" else base
        check = f"_input({name!r}, {name}, {base})"
        if field["kind"] == "list":
            return f"Sequence[{hint}]", f"_signal_list({name!r}, {name}, {base})"
        if field["kind"] == "optional":
            return f"{hint} | None", f"None if {name} is None else {check}"
        if field["kind"] == "one":
            return hint, check
        raise ValueError(f"Unknown input kind: {field['kind']}")

    _keys(field, "name", "type", "default", "nullable", "choices", "min", "gt", "lt")
    hint, check = PARAMS[kind]
    options = ""
    if kind == "int":
        options = ", integer=True"
        field = {**field, "min": max(0, field.get("min", 0))}
    if kind == "choice":
        hint = "Literal[" + ", ".join(map(repr, field["choices"])) + "]"
        options = f", {tuple(field['choices'])!r}"
    for key in ("min", "gt", "lt"):
        if key in field:
            bound = _params.number(name, field[key]) if kind == "int" else field[key]
            options += f", {key}={bound!r}"
    value = f"_params.{check}({name!r}, {name}{options})"
    if field.get("nullable"):
        return f"{hint} | None", f"None if {name} is None else {value}"
    return hint, value


def _default(field):
    value = field.get("default")
    if isinstance(value, float):
        return _params.number(field["name"], value)
    if field["type"] == "floats" and value is not None:
        return _params.numbers(field["name"], value)
    return value


def _references(source):
    return {node.id for node in ast.walk(ast.parse(source))
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load)}


def _wrapper(signal, extension, variants):
    _keys(signal, "name", "doc", "inputs", "params", "outputs", "generic")
    concrete = _name(signal["name"])
    name = _name(signal.get("generic", concrete))
    inputs = signal.get("inputs", ())
    fields = [*inputs, *signal.get("params", ())]
    outputs = signal["outputs"]
    if not outputs:
        raise ValueError(f"{name}: no outputs")
    for output in outputs:
        _keys(output, "name", "type")
    used = {"id", "type", "name", "params", "self", "super", *dir(Number)}
    # Input checks pass the expected class by name inside __init__.
    used.update(_base(field["type"]) for field in inputs)
    attributes = fields + (outputs if len(outputs) > 1 else [])
    for field in attributes:
        key = _name(field["name"])
        if key in used:
            raise ValueError(f"{name}: conflicting field {key!r}")
        used.add(key)

    defaults = {f["name"]: _default(f) for f in fields
                if f.get("kind") == "optional" or "default" in f}
    by_name = {f["name"]: f for f in fields}
    order = _ORDER.get(name) or sorted(by_name, key=defaults.__contains__)
    if set(order) != by_name.keys():
        raise ValueError(f"{name}: constructor arguments do not match fields")
    source = None
    if variants:
        # The generic input is the one that varies across registrations.
        source, = (f["name"] for i, f in enumerate(inputs)
                   if any(v["inputs"][i]["type"] != f["type"] for v in variants))
    arguments, params, properties = [], [], []
    for key in order:
        hint, value = _field(by_name[key])
        if key == source:
            hint = " | ".join(_field(v["inputs"][inputs.index(by_name[key])])[0] for v in variants)
            value = f"_input({key!r}, {key}, self._value_type)"
        default = f" = {defaults[key]!r}" if key in defaults else ""
        arguments.append(f"        {key}: {hint}{default},")
        params.append(f"            {key!r}: {value},")
        hint = hint.replace("Iterable[", "Sequence[").replace("Number | float", "Number")
        properties.append(f"    {key} = Param[{hint}]()")

    yield ""
    yield ""
    if extension and not variants:
        yield f"@register_signal_type(type_name={concrete!r})"
    base = "Signal" if variants else _base(outputs[0]["type"]) if len(outputs) == 1 else "_Node"
    yield f"class {name}({base}):"
    if signal.get("doc"):
        yield f"    {signal['doc']!r}"
    if defaults:
        yield f"    _defaults = {defaults!r}"
    if inputs:
        yield f"    _inputs = {tuple(f['name'] for f in inputs)!r}"
    if len(outputs) > 1:
        for output in outputs:
            properties.append(f"    {output['name']} = Output({_base(output['type'])})")
    # Class-body assignments can hide names that later descriptors need.
    references = _references("\n".join(prop.lstrip() for prop in properties))
    for field in attributes:
        if field["name"] in references:
            raise ValueError(f"{name}: conflicting field {field['name']!r}")
    instruments = tuple(
        key for key, field in by_name.items()
        if field["type"] == "instrument" and (key != "instrument" or key in defaults)
    )
    if instruments:
        yield f"    _instrument_fields = {instruments!r}"
    yield ""
    if properties:
        yield from properties
        yield ""
    if variants:
        kinds = {_base(v["outputs"][0]["type"]): v["name"] for v in variants}
        yield "    _variants: dict[type[Signal], type[Signal]] = {}"
        yield "    _value_type: type[Signal]"
        yield "    _type: str"
        for kind in reversed(kinds):
            annotation = "Number | float" if kind == "Number" else kind
            yield "    @overload"
            yield "    def __new__("
            yield "        cls,"
            for key, arg in zip(order, arguments, strict=True):
                yield f"        {key}: {annotation}," if key == source else arg
            yield f"    ) -> _{name}{kind}: ..."
        yield "    def __new__(cls, *args, **kwargs):"
        yield f"        if cls is {name}:"
        index = order.index(source)
        yield f"            source = args[{index}] if len(args) > {index} else kwargs.get({source!r})"
        yield "            for kind, variant in cls._variants.items():"
        yield "                if isinstance(source, kind):"
        yield "                    return object.__new__(variant)"
        if "Number" in kinds:
            yield f"            cls = _{name}Number"
        else:
            yield f"            raise TypeError('{source} must be one of: {', '.join(kinds)}')"
        yield "        return object.__new__(cls)"
        yield ""
    yield "    def __init__("
    yield "        self,"
    yield from arguments
    yield "    ) -> None:"
    constructor = "self._type" if variants else repr(concrete)
    yield f"        super().__init__({constructor}, {{"
    yield from params
    yield "        })"
    if variants:
        for kind, concrete in kinds.items():
            yield ""
            yield ""
            if extension:
                yield f"@register_signal_type(type_name={concrete!r})"
            parent = f"_{name}Number" if kind == "Integer" and "Number" in kinds else name
            yield f"class _{name}{kind}({parent}, {kind}):"
            yield f"    _type = {concrete!r}"
            yield f"    _value_type = {kind}"
        yield ""
        for kind in kinds:
            if kind != "Number":
                yield f"{name}._variants[{kind}] = _{name}{kind}"


def generate(schema, module=None):
    _keys(schema, "signals", "custom_types")
    signals = schema["signals"]
    header = "# Generated by monte.signals._codegen"
    if module:
        from monte.signals import generated
        from monte.signals.serde import registered_signal_types
        _BUILTINS = registered_signal_types()

        signals = [s for s in signals if s["name"] not in _BUILTINS]
        header += f" --module {module}"

    variants = {}
    for signal in signals:
        if family := signal.get("generic"):
            variants.setdefault(family, []).append(signal)
    # A family can start with any registered type. Integer inherits the Number
    # version when present, so its base class must be emitted first.
    for versions in variants.values():
        versions.sort(key=lambda s: s["outputs"][0]["type"] != "number")
    wrappers = []
    exports = []
    for signal in signals:
        name = signal.get("generic", signal["name"])
        versions = variants.get(name, ())
        if versions and (signal is not versions[0] or (module and name in _BUILTINS)):
            continue
        exports.append(name)
        wrappers.extend(_wrapper(signal, module, versions if len(versions) > 1 else None))
    shared = []
    if module:
        for family, versions in variants.items():
            if family not in _BUILTINS:
                continue
            shared.append(family)
            for version in versions:
                kind = _base(version["outputs"][0]["type"])
                concrete = version["name"]
                wrappers.extend([
                    "", "", f"@register_signal_type(type_name={concrete!r})",
                    f"class _{family}{kind}({family}, {kind}):",
                    f"    _type = {concrete!r}", f"    _value_type = {kind}", "",
                    f"{family}._variants[{kind}] = _{family}{kind}",
                ])
    used = _references("\n".join(wrappers))
    custom = []
    value_types = []
    for kind in schema["custom_types"]:
        base = _base(kind)
        if base not in used:
            continue
        if module and hasattr(generated, base):
            shared.append(base)
        else:
            used.add("Signal")
            value_types.append(base)
            custom.extend(["", "", f"class {base}(Signal):", "    pass"])

    lines = [header + ". Do not edit.", "from __future__ import annotations", ""]
    for package, names in (
        ("collections.abc", ["Iterable", "Mapping", "Sequence"]),
        ("typing", ["Any", "Literal", "overload"]),
        ("monte.signals", ["_params", "register_signal_type"]),
        ("monte.signals.generated", shared),
        ("monte.signals.signal", ["Integer", "Number", "Output", "Param", "Signal", "Text", "_Node", "_input", "_signal_list"]),
    ):
        imports = ", ".join(name for name in names if name in used)
        if imports:
            lines.append(f"from {package} import {imports}")
    lines.extend(custom)
    lines.extend(wrappers)
    if variants:
        lines.extend(["", "", "_VARIANTS = {"])
        for name, versions in variants.items():
            for version in versions:
                kind = _base(version["outputs"][0]["type"])
                wrapper = name if len(versions) == 1 and name in exports else f"_{name}{kind}"
                lines.append(f"    {version['name']!r}: {wrapper},")
        lines.append("}")
    lines.extend(["", "", "_SIGNALS = [", *(f"    {name!r}," for name in exports), "]"])
    lines.extend(["", f"__all__ = [*_SIGNALS{''.join(f', {name!r}' for name in value_types)}]", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--module", help="Generate an extension module with no built-in Signals.")
    sys.stdout.write(generate(json.load(sys.stdin), parser.parse_args().module))
