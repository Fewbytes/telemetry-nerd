"""Suite-wide pytest setup."""

import os

# Polars sizes its rayon thread pool to every core it sees and its idle workers spin (sched_yield)
# while a test's tiny frames run: one file (tests/unit/test_bucket_state.py) burned ~78 s of sys CPU
# for 16 s wall, and the suite used ~1.8 cores while running serially. The test frames are far too
# small to gain from threads, so cap the pool. It is read once, at the first `import polars`, hence
# here, before any test module imports the package; an explicit POLARS_MAX_THREADS still wins.
os.environ.setdefault("POLARS_MAX_THREADS", "1")
