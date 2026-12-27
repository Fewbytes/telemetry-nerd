# syntax=docker/dockerfile:1
# Telemetry Nerd daemon image (bead ijg.1; Rust daemon, spec 2026-12-24 section 8.3, 69ix.27.2):
# the telemetry-nerd binary (workspace UI embedded, HTTP API, MCP at /mcp) plus the optional
# compute package in /opt/venv (models; tier-2 code runs in kernels of the same Python).
# Build:  just docker-build        Run:  just docker-run
# `--build-arg EXTRAS=analysis` builds the -full variant (scipy, statsmodels, scikit-learn, ...;
# just docker-build-full). Python is not on the daemon's path: a broken venv costs compute only,
# and /api/health reports it.
#
# Stages: ui (node) -> rust (the binary, ui/dist embedded) -> compute (the wheel into /opt/venv)
# -> final (python slim: the venv's interpreter, the binary, nothing else).
#
# DAEMON=prebuilt (the release, 69ix.27.8) skips ui and rust: the binary is the release's own
# static musl build for the image's arch, the same attested bytes users download, from the build
# context `daemon-bin` holding telemetry-nerd-amd64 / telemetry-nerd-arm64 (buildx
# `--build-context daemon-bin=<dir>`). Building them under QEMU for arm64 took hours.

ARG RUST_VERSION=1.100.1
ARG DAEMON=build

FROM node:26-trixie-slim AS ui
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN npm ci
COPY ui/ ./
RUN npm run build

# The daemon binary, built from source for the image's own libc (glibc, trixie; the release's
# static musl binaries are for the plugin). DuckDB's C++ (duckdb-rs `bundled`) needs g++.
# The toolchain is Dockerfile.line's RUST_VERSION; bump both together.
FROM docker.io/library/rust:${RUST_VERSION}-slim-trixie AS rust
# g++: its static libstdc++ (DuckDB's official static library is C++); curl for scripts/duckdb-lib.
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends g++ make curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
# build.rs reads the product version from pyproject.toml and embeds ui/dist; there is no .git in
# the context, so the commit comes from GIT_SHA (TN_COMMIT at run time says the same).
# The crates also include_str! the files shared with the Python side (catalog packs, public
# sources, the compute protocol schema).
COPY pyproject.toml ./
COPY src/telemetry_nerd/catalog/packs/ src/telemetry_nerd/catalog/packs/
COPY src/telemetry_nerd/sources/public-sources.toml src/telemetry_nerd/sources/
COPY src/telemetry_nerd/compute/compute.schema.json src/telemetry_nerd/compute/
COPY rust/ rust/
# DuckDB is linked from its official static libraries (sha256-pinned), never compiled here.
COPY .cargo/ .cargo/
COPY scripts/duckdb-lib scripts/duckdb.pins scripts/
COPY --from=ui /ui/dist ui/dist
ARG GIT_SHA=""
# JOBS: cargo's -j (a shared build host: `--build-arg JOBS=3`)
ARG JOBS=""
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/rust/target,sharing=locked \
    --mount=type=cache,target=/root/.cache/telemetry-nerd/duckdb,sharing=locked \
    scripts/duckdb-lib --link \
 && TN_BUILD_COMMIT="$GIT_SHA" \
    cargo build ${JOBS:+-j "$JOBS"} --release --locked --manifest-path rust/Cargo.toml -p tn-daemon --bin telemetry-nerd \
 && cp rust/target/release/telemetry-nerd /usr/local/bin/telemetry-nerd \
 && /usr/local/bin/telemetry-nerd --version

FROM rust AS daemon-build

FROM scratch AS daemon-prebuilt
ARG TARGETARCH
COPY --from=daemon-bin --chmod=755 telemetry-nerd-${TARGETARCH} /usr/local/bin/telemetry-nerd

FROM daemon-${DAEMON} AS daemon

# The compute package (the telemetry-nerd-compute distribution) and its dependencies
# at uv.lock's pins (-c from `uv export`; a bare `uv pip install` of the wheel would take the
# newest its bounds allow, jesb). No UI in this wheel (the binary serves it).
# ruptures has no cp314 wheel yet (sdist only), so the full variant needs a compiler here; the
# toolchain stays in this build stage and never reaches the final image.
FROM ghcr.io/astral-sh/uv:python3.14-trixie-slim AS compute
WORKDIR /src
ARG EXTRAS=""
COPY pyproject.toml uv.lock ./
COPY src/ src/
RUN uv build --wheel --out-dir /dist \
 && if [ -n "$EXTRAS" ]; then apt-get update -qq && apt-get install -y -qq --no-install-recommends build-essential; fi \
 && uv venv /opt/venv \
 && spec=$(ls /dist/*.whl) \
 && if [ -n "$EXTRAS" ]; then spec="$spec[$EXTRAS]"; fi \
 && uv export --frozen --no-dev --no-emit-project --all-extras --no-hashes -o /tmp/constraints.txt \
 && VIRTUAL_ENV=/opt/venv uv pip install -c /tmp/constraints.txt "$spec"
# Slim the venv: strip debug symbols from native extensions. The slim image has no pyarrow; the
# full image has it for tier-2 code (pandas.read_parquet and friends need its format modules,
# which stay), minus its C++/Cython development files, tests and Flight (RPC, ~20 MB). The
# analysis extra's packages (scipy, statsmodels, scikit-learn, pandas, ...) ship test suites
# inside the package: drop those too.
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends binutils \
 && sp=$(/opt/venv/bin/python -c 'import sysconfig; print(sysconfig.get_paths()["purelib"])') \
 && if [ -d "$sp/pyarrow" ]; then \
      rm -rf "$sp/pyarrow/include" "$sp/pyarrow/tests" \
      && find "$sp/pyarrow" -type f \( -name '*.pyx' -o -name '*.pxd' -o -name '*.pxi' -o -name '*.h' -o -name '*.cc' \) -delete \
      && rm -f "$sp"/pyarrow/_flight*.so "$sp"/pyarrow/libarrow_flight* "$sp"/pyarrow/libarrow_python_flight* "$sp"/pyarrow/flight.py \
      && rm -f "$sp"/pyarrow/_pyarrow_cpp_tests*.so; \
    fi \
 && find "$sp" -type d -name tests \( -path "$sp/scipy/*" -o -path "$sp/statsmodels/*" -o -path "$sp/sklearn/*" -o -path "$sp/pandas/*" -o -path "$sp/pywt/*" -o -path "$sp/ruptures/*" \) -prune -exec rm -rf {} + \
 && find /opt/venv -name '__pycache__' -type d -prune -exec rm -rf {} + \
 && find /opt/venv -type f \( -name '*.so' -o -name '*.so.[0-9]*' \) -exec strip --strip-unneeded {} + \
 && /opt/venv/bin/telemetry-nerd-compute --version --json \
 && /opt/venv/bin/python -c 'import sys; sys.modules["pyarrow"] = None; import telemetry_nerd.compute.server, telemetry_nerd.kernels.loop' \
 && if [ -n "$EXTRAS" ]; then /opt/venv/bin/python -c 'import scipy.stats, statsmodels.api, sklearn.cluster, ruptures, pywt, pyarrow.compute, pyarrow.parquet'; fi

FROM python:3.14-slim-trixie
# The image has no .git, so /api/health reports the build's commit from this (deploy/staging).
ARG GIT_SHA=""
RUN useradd --system --create-home --uid 10001 tn \
 && mkdir /data && chown tn:tn /data
COPY --from=compute /opt/venv /opt/venv
COPY --from=daemon /usr/local/bin/telemetry-nerd /usr/local/bin/telemetry-nerd
# /opt/venv/bin is not on PATH: the daemon finds compute through TN_COMPUTE (spec 5.2), and the
# venv's own `telemetry-nerd` script (the Python CLI, until 69ix.27.4) must not shadow the binary.
ENV PYTHONUNBUFFERED=1 \
    TN_COMMIT=$GIT_SHA \
    TN_COMPUTE=/opt/venv/bin/telemetry-nerd-compute \
    TN_DATA_DIR=/data \
    TN_HOST=0.0.0.0 \
    TN_PORT=7070
# Inside the container the daemon binds 0.0.0.0 (a loopback bind is unreachable through the
# published port). The Host/Origin allowlist stays loopback-only: reach it via
# `-p 127.0.0.1:7070:7070` -> http://127.0.0.1:7070. Other hostnames need TN_ALLOWED_HOSTS.
# There is no authentication: never publish the port on a public interface.
USER tn
VOLUME /data
EXPOSE 7070
# The binary probes its own /api/health (no Python, no curl in the health path).
HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
    CMD ["telemetry-nerd", "health"]
ENTRYPOINT ["telemetry-nerd"]
CMD ["serve"]
