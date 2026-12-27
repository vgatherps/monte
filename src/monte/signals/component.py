from graphlib import CycleError, TopologicalSorter

from . import generated
from .signal import Number


class LinearCombination(generated.LinearCombination):
    def __post_init__(self) -> None:
        super().__post_init__()
        if len(self.weights) != len(self.signals):
            raise ValueError("weights and signals must have the same length")


class TreeEnsemble(generated.TreeEnsemble):
    def __post_init__(self) -> None:
        super().__post_init__()
        for i, tree in enumerate(self.trees):
            size = len(tree["left_children"])
            if not size:
                raise ValueError(f"trees[{i}] must contain at least one node")
            if any(len(values) != size for values in tree.values()):
                raise ValueError(f"trees[{i}] node arrays must have equal lengths")
            graph = TopologicalSorter()
            for node, (left, right) in enumerate(zip(tree["left_children"], tree["right_children"])):
                if left == right == -1:
                    continue
                if not (0 <= left < size and 0 <= right < size):
                    raise ValueError(f"trees[{i}] node {node} has invalid child indices ({left}, {right})")
                feature = tree["split_indices"][node]
                if not 0 <= feature < len(self.signals):
                    raise ValueError(f"trees[{i}] node {node} split_index {feature} out of range")
                graph.add(node, left, right)
            try:
                graph.prepare()
            except CycleError as exc:
                raise ValueError(f"trees[{i}] contains a cycle") from exc


def Aggregate(
    input_signal: Number | float,
    mode: str,
    sample_signal: Number | float | None = None,
    start_ns: int | None = None,
) -> Number:
    """Read one running statistic from the samples at or after start_ns."""
    if mode not in generated.RunningStats._outputs:
        raise ValueError("mode must be one of " + ", ".join(generated.RunningStats._outputs))
    return getattr(generated.RunningStats(input_signal, sample_signal, start_ns), mode)
