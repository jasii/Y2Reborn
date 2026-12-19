"""Run local Rust checks for explicit Cargo packages or the full release gate."""

import argparse
from pathlib import Path
import re
import subprocess
import time


ROOT = Path(__file__).resolve().parents[2]


def run(*command, require_pass=False, cwd=ROOT):
    print("+", *command, flush=True)
    start = time.monotonic()
    passed = False
    with subprocess.Popen(
        command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    ) as process:
        for line in process.stdout:
            print(line, end="", flush=True)
            if re.match(r"^test result: ok\. [1-9][0-9]* passed;", line):
                passed = True
    print(f"Elapsed {time.monotonic() - start:.1f}s", flush=True)
    if process.returncode:
        raise SystemExit(process.returncode)
    if require_pass and not passed:
        raise SystemExit("No passing tests matched. Check the filter or run the entire package.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("packages", nargs="*", help="affected Cargo package names")
    parser.add_argument("--test-only", metavar="FILTER", help="isolated test edits in one package")
    parser.add_argument("--full", action="store_true", help="workspace and sibling Y2Linux gate")
    args = parser.parse_args()
    platform = ROOT.parent / "Y2Linux"
    gate = platform / "tools/development/platform-gate.sh"
    if args.full:
        if args.packages or args.test_only is not None:
            parser.error("--full cannot be combined with packages or filters")
        if not gate.is_file():
            parser.error(f"missing platform gate at {gate}")
        run("cargo", "fmt", "--all", "--check")
        scope = ["--workspace"]
    else:
        if not args.packages:
            parser.error("name the affected packages or use --full")
        if args.test_only is not None and (
            len(args.packages) != 1 or not args.test_only.strip() or args.test_only.startswith("-")
        ):
            parser.error("--test-only needs one package and a nonempty test name or module")
        scope = [arg for package in args.packages for arg in ("-p", package)]
        run("cargo", "fmt", *scope, "--check")

    run("cargo", "clippy", "--locked", *scope, "--all-targets", "--", "-D", "warnings")
    tests = ["cargo", "test", "--locked", *scope]
    if args.test_only:
        run(*tests, "--color", "never", args.test_only, require_pass=True)
    else:
        run(*tests, "--no-fail-fast")
    if args.full:
        run("sh", str(gate), cwd=platform)


if __name__ == "__main__":
    main()
