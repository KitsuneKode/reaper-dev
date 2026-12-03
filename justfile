set shell := ["bash", "-euo", "pipefail", "-c"]

export RUSTC_WRAPPER := `command -v sccache >/dev/null 2>&1 && echo sccache || echo ""`

default:
    @just --list

# Full verification gate (Rust + TypeScript + Oxc + Bun + React Doctor 100/100 + shellcheck)
gate:
    ./bin/reaper-gate

# End-to-end rehearsal (bundle hygiene, CLI contracts, real bridge API, headless Cairo proofs)
rehearse:
    ./bin/reaper-rehearse

# Format all Rust and TypeScript sources
fmt:
    cargo fmt --all
    bun run fmt

# Incremental TypeScript project-reference check (Studio + Electron)
typecheck:
    bun run typecheck

# Regenerate TypeScript protocol bindings from reaper-core via ts-rs
typegen:
    bun run typegen

# Run all Rust and Bun unit tests
test:
    cargo test --workspace
    bun test

# Build release Rust binaries + Studio + Electron bundles
build:
    bun run build
    cargo build --release --workspace

# Install built binaries and Studio into ~/.local and restart reaper-bridge
install: build
    ./bin/reaper install --prefix "$HOME/.local"
    systemctl --user restart reaper-bridge.service
    reaper doctor

# Run Vite dev server + bridge concurrently
dev:
    bun run dev

# Run live environment diagnostics
doctor:
    reaper doctor
