#!/bin/sh
# build the wheel and install it into the repository's .venv (run from rust/tn-nullsim)
set -e
rm -rf dist
uvx maturin build --release -o dist -q
uv pip install -q --python ../../.venv --reinstall dist/tn_nullsim-*.whl
