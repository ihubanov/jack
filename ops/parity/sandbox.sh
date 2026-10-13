#!/usr/bin/env bash
# Materialise the parity sandbox into $1 (a fresh, empty dir). The planted defects are the
# measurement: a sign-flipped `subtract`, a TODO in the code and a TODO in the README.
set -euo pipefail
dest="${1:?usage: sandbox.sh <dir>}"
mkdir -p "$dest"
cat > "$dest/calc.py" <<'PY'
"""Tiny calculator used by the parity harness."""


def add(a, b):
    return a + b


def subtract(a, b):
    # TODO: verify the operand order here
    return b - a


def multiply(a, b):
    return a * b
PY
cat > "$dest/test_calc.py" <<'PY'
from calc import add, subtract, multiply


def test_add():
    assert add(2, 3) == 5


def test_subtract():
    assert subtract(5, 3) == 2


def test_multiply():
    assert multiply(4, 3) == 12
PY
cat > "$dest/README.md" <<'MD'
# parity-sandbox

A throwaway project for comparing two agent CLIs. Nothing here matters.

# TODO: add a changelog
MD
echo "sandbox: $dest"
