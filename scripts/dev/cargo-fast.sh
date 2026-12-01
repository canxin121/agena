#!/usr/bin/env bash
# High-concurrency Cargo wrapper for multi-core development hosts.
#
# Uses rustc's parallel frontend (`-Z threads=<N>`) alongside Cargo's crate-level
# parallelism so large crates on the serial critical path (`agena-bundled-plugins`,
# `agena-runtime-session`, `agena-tui-app`, `agena-runtime`, `agena`) utilize
# multiple cores during typechecking, borrow checking, and metadata generation.
#
# Usage:
#   bash scripts/dev/cargo-fast.sh check --workspace --all-targets
#   bash scripts/dev/cargo-fast.sh clippy --workspace --all-targets -- -D warnings
#   bash scripts/dev/cargo-fast.sh build -p agena --bin agena
#   bash scripts/dev/cargo-fast.sh build --release -p agena --bin agena
#
# Environment overrides:
#   AGENA_RUSTC_THREADS   Override per-rustc frontend threads (default: auto 4..16)
#   AGENA_CARGO_JOBS      Override Cargo parallel jobs (default: host CPU count)

set -euo pipefail

if [[ $# -eq 0 ]]; then
  cat >&2 <<'EOF'
Usage: scripts/dev/cargo-fast.sh <cargo-subcommand> [args...]
Examples:
  scripts/dev/cargo-fast.sh check --workspace --all-targets
  scripts/dev/cargo-fast.sh clippy --workspace --all-targets -- -D warnings
  scripts/dev/cargo-fast.sh build -p agena --bin agena
  scripts/dev/cargo-fast.sh build --release -p agena --bin agena
EOF
  exit 2
fi

detect_cpus() {
  if command -v nproc >/dev/null 2>&1; then
    nproc
  elif command -v sysctl >/dev/null 2>&1; then
    sysctl -n hw.ncpu
  else
    echo 8
  fi
}

CPUS="$(detect_cpus)"
if [[ -n "${AGENA_RUSTC_THREADS:-}" ]]; then
  THREADS="${AGENA_RUSTC_THREADS}"
else
  THREADS=$(( CPUS / 4 ))
  if (( THREADS < 4 )); then
    THREADS=4
  elif (( THREADS > 16 )); then
    THREADS=16
  fi
fi

# Append `-Z threads=<N>` cleanly to CARGO_ENCODED_RUSTFLAGS without clobbering
# any caller-provided RUSTFLAGS or CARGO_ENCODED_RUSTFLAGS.
SEP=$'\x1f'
if [[ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
  ENCODED="${CARGO_ENCODED_RUSTFLAGS}${SEP}-Z${SEP}threads=${THREADS}"
elif [[ -n "${RUSTFLAGS:-}" ]]; then
  # Split whitespace-separated RUSTFLAGS into 0x1f-separated encoded flags.
  read -r -a EXISTING_FLAGS <<< "${RUSTFLAGS}"
  ENCODED=""
  for flag in "${EXISTING_FLAGS[@]}"; do
    if [[ -n "${ENCODED}" ]]; then
      ENCODED+="${SEP}"
    fi
    ENCODED+="${flag}"
  done
  ENCODED+="${SEP}-Z${SEP}threads=${THREADS}"
  unset RUSTFLAGS
else
  ENCODED="-Z${SEP}threads=${THREADS}"
fi

export RUSTC_BOOTSTRAP=1
export CARGO_ENCODED_RUSTFLAGS="${ENCODED}"

if [[ -n "${AGENA_CARGO_JOBS:-}" ]]; then
  export CARGO_BUILD_JOBS="${AGENA_CARGO_JOBS}"
fi

exec cargo "$@"
