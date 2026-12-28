"""CLI for deterministic committed JSON Schema generation and drift checks."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from orchestrator_runtime.protocol.registry import (
    render_schema_files,
    write_schema_files,
)


ROOT = Path(__file__).resolve().parents[4]
DEFAULT_OUTPUT = ROOT / "packages" / "protocol" / "schemas"


def check_schema_files(output_dir: Path) -> list[str]:
    expected = render_schema_files()
    actual_names = (
        {path.name for path in output_dir.glob("*.json")}
        if output_dir.is_dir()
        else set()
    )
    drift = sorted(actual_names.symmetric_difference(expected))
    for filename, content in expected.items():
        path = output_dir / filename
        if path.is_file() and path.read_text(encoding="utf-8") != content:
            drift.append(filename)
    return sorted(set(drift))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    args = parser.parse_args(argv)

    if args.check:
        drift = check_schema_files(args.output)
        if drift:
            print("Protocol schema drift: " + ", ".join(drift), file=sys.stderr)
            print(
                "Run: npm --prefix packages/protocol run generate",
                file=sys.stderr,
            )
            return 1
        print(f"Protocol schemas current: {len(render_schema_files())}")
        return 0

    write_schema_files(args.output)
    print(f"Generated {len(render_schema_files())} schemas in {args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
