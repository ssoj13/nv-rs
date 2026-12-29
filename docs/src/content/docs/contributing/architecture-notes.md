---
title: Architecture Notes & Ship's Log
description: Map of internal engineering logs (PLAN.md, COVERAGE.md, AGENTS.md, DIAGRAMS.md) and post-split audit ledgers.
sidebar:
  order: 2
---

`nv-rs` maintains a set of root-level engineering logs ("the ship's log") to track architecture decisions, platform verification checkpoints, active work queues, and FFI symbol coverage.

![Safety and C-ABI Invariants Across Rust and CUDA/OptiX](../../../../slides/safety-invariants.svg)

## Ship's Log & Internal Docs Map

| Document | Role |
|---|---|
| `PLAN.md` | Single authoritative plan: status, open items, decisions (ADR), done history, refuted findings, verification gates. |
| `AGENTS.md` / `DIAGRAMS.md` | Repository engineering guide, workspace boundaries, and architecture dataflow diagrams. |
| `COVERAGE.md` | Generated symbol inventory and coverage matrix produced by `cargo xtask coverage generate` from `coverage/`, recording **bound**, **wrapped**, and **tested-on-gpu** status per library. Do not edit manually. |

## Workspace Boundaries (`Cargo.toml`)

- Active workspace members are `crates/*` and `xtask`.
- `spikes` (throwaway proofs with their own toolchains and lockfiles), `device` (`cuda-oxide` device-code workspace pinned in `device/rust-toolchain.toml` to `1.99.1`), and `python` (`nv-py` maturin/PyO3 extension workspace) are excluded from the root host workspace.

## Audit Archive

Closed historical plans and audit ledgers (`plan1.md`–`plan5.md`, `HANDOFF.md`, `wave_final.md`, `docs/old/mastermind/`, `audit/2026-11-23/`, `audit/2026-11-24/`, `audit/2026-11-29/`, `audit/history/`) were pruned after consolidation into `PLAN.md` and `CHANGELOG.md` and remain preserved in git history.
