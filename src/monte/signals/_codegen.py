"""Read signal_sampling --describe-signals JSON on stdin and write Python on stdout."""

import argparse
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
    "float": ("int | float", "number", "int", "float"),
    "int": ("int", "number", "int"),
    "floats": ("Iterable[int | float]", "numbers", "Iterable", "Sequence", "int", "float"),
    "trees": ("Iterable[Mapping[str, Any]]", "trees", "Iterable", "Sequence", "Mapping", "Any"),
    "bool": ("bool", "boolean", "bool"),
    "string": ("str", "string", "str"),
    "instrument": ("str", "string", "str"),
    "choice": ("str", "string", "Literal"),
}


_IMPORTS = (
    ("collections.abc", ["Iterable", "Mapping", "Sequence"]),
    ("typing", ["Any", "Literal", "overload"]),
    ("monte.signals", ["_params", "register_signal_type"]),
    ("monte.signals.signal", ["Integer", "Number", "NumberInput", "Output", "Param", "Signal", "Text",
                              "_Node", "_input", "_signal_list", "_variant"]),
)
_RUNTIME_NAMES = {name for _, names in _IMPORTS for name in names} | {
    "bool", "dict", "float", "int", "isinstance", "len", "object", "str", "super", "type", "TypeError",
}


def _name(name, reserved=()):
    if not name.isidentifier() or iskeyword(name) or name.startswith("_"):
        raise ValueError(f"Not a public Python identifier: {name!r}")
    if name in reserved:
        raise ValueError(f"Conflicting Python name: {name!r}")
    return name


def _keys(data, *allowed):
    unknown = data.keys() - set(allowed)
    if unknown:
        raise ValueError(f"Unknown fields: {sorted(unknown)}")


def _base(kind):
    return {"number": "Number", "integer": "Integer", "text": "Text"}.get(kind, _name(kind))


def _field(field, used):
    name, kind = field["name"], field["type"]
    if "kind" in field:
        _keys(field, "name", "type", "kind")
        base = _base(kind)
        hint = "NumberInput" if kind == "number" else base
        used.update((base, hint))
        if field["kind"] == "list":
            used.update(("Sequence", "_signal_list"))
            return f"Sequence[{hint}]", f"_signal_list({name!r}, {name}, {base})"
        used.add("_input")
        check = f"_input({name!r}, {name}, {base})"
        if field["kind"] == "optional":
            return f"{hint} | None", f"None if {name} is None else {check}"
        if field["kind"] == "one":
            return hint, check
        raise ValueError(f"Unknown input kind: {field['kind']}")

    _keys(field, "name", "type", "default", "nullable", "choices", "min", "gt", "lt")
    hint, check, *names = PARAMS[kind]
    used.update(("_params", *names))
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


def _wrapper(signal, name, family, extension, imports, signature):
    _keys(signal, "name", "doc", "inputs", "params", "outputs", "generic")
    inputs = signal.get("inputs", ())
    fields = [*inputs, *signal.get("params", ())]
    outputs = signal["outputs"]
    if not outputs:
        raise ValueError(f"{name}: no outputs")
    for output in outputs:
        _keys(output, "name", "type")
    defaults = {f["name"]: _default(f) for f in fields
                if f.get("kind") == "optional" or "default" in f}
    by_name = {f["name"]: f for f in fields}
    order = _ORDER.get(signal["name"]) or sorted(by_name, key=defaults.__contains__)
    if set(order) != by_name.keys():
        raise ValueError(f"{name}: constructor arguments do not match fields")

    used = set()
    params, properties = [], []
    for key in order:
        field = by_name[key]
        hint, value = _field(field, used)
        default = f" = {defaults[key]!r}" if key in defaults else ""
        signature[key] = f"{hint}{default}"
        params.append(f"            {key!r}: {value},")
        if field["type"] == "number":
            hint = hint.replace("NumberInput", "Number")
        elif field["type"] in ("floats", "trees"):
            hint = hint.replace("Iterable[", "Sequence[")
        properties.append(f"    {key} = Param[{hint}]()")
    if fields:
        used.add("Param")
    if len(outputs) > 1:
        used.add("Output")
        for output in outputs:
            base = _base(output["type"])
            used.add(base)
            properties.append(f"    {output['name']} = Output({base})")
    # Descriptors and input checks must still see the names they use.
    reserved = used.union(dir(Number), {
        "id", "type", "name", "params", "self", "cls", "super", "overload", "register_signal_type",
    })
    for field in fields + (outputs if len(outputs) > 1 else []):
        key = _name(field["name"])
        if key in reserved:
            raise ValueError(f"{name}: conflicting field {key!r}")
        reserved.add(key)

    yield ""
    yield ""
    if extension:
        used.add("register_signal_type")
        yield f"@register_signal_type(type_name={signal['name']!r})"
    base = _base(outputs[0]["type"]) if len(outputs) == 1 else "_Node"
    used.add(base)
    imports.update(used)
    yield f"class {name}({family + ', ' if family else ''}{base}):"
    if signal.get("doc") and not family:
        yield f"    {signal['doc']!r}"
    if defaults:
        yield f"    _defaults = {defaults!r}"
    if inputs:
        yield f"    _inputs = {tuple(f['name'] for f in inputs)!r}"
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
    yield "    def __init__("
    yield "        self,"
    for key, hint in signature.items():
        yield f"        {key}: {hint},"
    yield "    ) -> None:"
    yield f"        super().__init__({signal['name']!r}, {{"
    yield from params
    yield "        })"


def _family(name, versions, signatures):
    first = versions[0]
    sources = [f["name"] for i, f in enumerate(first["inputs"])
               if any(v["inputs"][i]["type"] != f["type"] for v in versions)]
    yield ""
    yield ""
    yield f"class {name}:"
    if first.get("doc"):
        yield f"    {first['doc']!r}"
    yield "    _variants: dict[type[Signal], type[Signal]] = {}"
    for kind, signature in signatures.items():
        # A number overload must have at least one non-integer argument.
        numeric = kind == "Number" and "Integer" in signatures
        for source in sources if numeric else [None]:
            yield "    @overload"
            yield "    def __new__("
            yield "        cls,"
            for key, hint in signature.items():
                if key == source:
                    hint = "Number | int | float"
                yield f"        {key}: {hint},"
            yield f"    ) -> _{name}{kind}: ..."
    # Pickle allocates the concrete subclass without constructor arguments.
    args = ", ".join(f"{key}=None" for key in next(iter(signatures.values())))
    values = ", ".join(f"{key}={key}" for key in sources)
    yield f"    def __new__(cls, {args}):"
    yield f"        if cls is {name}:"
    yield f"            cls = _variant(cls._variants, {values})"
    yield "        return object.__new__(cls)"


def generate(schema, module=None):
    _keys(schema, "signals", "custom_types")
    header = "# Generated by monte.signals._codegen"
    if module:
        from monte.signals import generated
        from monte.signals.serde import _BUILTINS

        header += f" --module {module}"

    groups = {}
    for signal in schema["signals"]:
        concrete = _name(signal["name"], _RUNTIME_NAMES)
        if module and concrete in _BUILTINS:
            continue
        name = _name(signal.get("generic", concrete), _RUNTIME_NAMES)
        groups.setdefault(name, []).append(signal)

    used = set()
    wrappers, exports, shared, variants = [], [], [], []
    for name, versions in groups.items():
        builtin = module and hasattr(getattr(generated, name, None), "_variants")
        if builtin:
            shared.append(name)
        else:
            exports.append(name)
        family = name if builtin or len(versions) > 1 else None
        classes, signatures = [], {}
        for signal in versions:
            kind = _base(signal["outputs"][0]["type"]) if family else None
            wrapper = f"_{name}{kind}" if family else name
            signatures[kind] = {}
            classes.extend(_wrapper(signal, wrapper, family, module, used, signatures[kind]))
            if family:
                classes.extend(["", f"{name}._variants[{kind}] = {wrapper}"])
            if "generic" in signal:
                variants.append(f"    {signal['name']!r}: {wrapper},")
        if family and not builtin:
            used.update(("Signal", "overload", "_variant"))
            wrappers.extend(_family(name, versions, signatures))
        wrappers.extend(classes)

    custom, value_types = [], []
    reserved = _RUNTIME_NAMES.union(groups, ("number", "integer", "text"))
    for kind in schema["custom_types"]:
        base = _name(kind, reserved)
        if base not in used:
            continue
        if module and base in generated.__all__ and base not in generated._SIGNALS:
            shared.append(base)
        else:
            used.add("Signal")
            value_types.append(base)
            custom.extend(["", "", f"class {base}(Signal):", "    pass"])

    lines = [header + ". Do not edit.", "from __future__ import annotations", ""]
    for package, names in _IMPORTS:
        imports = ", ".join(name for name in names if name in used)
        if imports:
            lines.append(f"from {package} import {imports}")
    if shared:
        lines.append(f"from monte.signals.generated import {', '.join(shared)}")
    lines.extend(custom)
    lines.extend(wrappers)
    if variants:
        lines.extend(["", "", "_VARIANTS = {", *variants, "}"])
    lines.extend(["", "", "_SIGNALS = [", *(f"    {name!r}," for name in exports), "]"])
    lines.extend(["", f"__all__ = [*_SIGNALS{''.join(f', {name!r}' for name in value_types)}]", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--module", help="Generate an extension module with no built-in Signals.")
    sys.stdout.write(generate(json.load(sys.stdin), parser.parse_args().module))
