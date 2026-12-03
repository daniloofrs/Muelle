# Muelle Stability & Regression Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate native heap-corruption (`0xC0000374`) and post-sleep taskbar recovery regressions in `daniloofrs/Muelle` using automated CI guardrails, unit tests, and one-command crash dump symbolization.

**Architecture:** Three zero-runtime-overhead defense layers: (1) ABI-safe manual COM vtable for `IUIAutomationPropertyChangedEventHandler` plus a static CI check (`scripts/Test-ComCallbackAbi.ps1`), (2) deterministic unit tests for `DockMirror` multi-monitor edge cases and `guard.rs` sleep/recovery transitions, and (3) `-WithSymbols` local installer builds paired with `scripts/Analyze-CrashDump.ps1`.

**Tech Stack:** Rust 2024 (`windows 0.62`, `cargo test`, `clippy`), PowerShell, GitHub Actions, Python 3.12 + `dbghelp.dll`.

## Global Constraints
- Rust edition `2024`, `clippy::perf = "deny"`, no `unwrap()`/`expect()` in non-test code.
- No test or script may modify the live Explorer taskbar or user registry.
- Keep `[profile.release]` in `Cargo.toml` unchanged.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace --locked` must pass cleanly.

## Review Focus
1. New `#[implement(...)]` COM callbacks taking `VARIANT`/`PROPVARIANT` by value (`0xC0000374` double-free).
2. Watchdog `PING_TIMEOUT_MS < 1000` causing false positives on Modern Standby wake.
3. `QueryInterface` with null `interface` out-pointer or unknown IID.
4. Local release builds without matching `.pdb` symbols.
5. Empty/primary-only monitor lists in `secondary_displays` / `max_display_scale`.

---

### Task 1: Validate and commit `VARIANT` double-free fix in `apps/dock/src/tray/native.rs`
- [x] Replace `#[implement(IUIAutomationPropertyChangedEventHandler)]` with `PropertyChangedCom` + `ManuallyDrop<VARIANT>`.
- [ ] Assert `QueryInterface(raw, &IUnknown::IID, ptr::null_mut()) == E_NOINTERFACE`.
- [ ] Run `cargo fmt --all -- --check`, `cargo test -p muelle tray::native::tests --locked`, `cargo clippy -p muelle --all-targets -- -D warnings`.
- [ ] Commit `apps/dock/src/tray/native.rs`.

### Task 2: Static COM callback ABI guardrail (`scripts/Test-ComCallbackAbi.ps1` + `.github/workflows/ci.yml`)
- [ ] Create `scripts/Test-ComCallbackAbi.ps1` scanning `apps/` and `crates/` for unsafe `#[implement]` callbacks.
- [ ] Run `.\scripts\Test-ComCallbackAbi.ps1`.
- [ ] Add `Check COM callback ABI safety` step to `.github/workflows/ci.yml`.
- [ ] Commit `scripts/Test-ComCallbackAbi.ps1` and `.github/workflows/ci.yml`.

### Task 3: Regression tests for `DockMirror` in `apps/dock/src/app/mirrors.rs`
- [ ] Add `secondary_displays_handles_empty_and_primary_only_lists` and `max_display_scale_with_no_mirrors_returns_primary_scale`.
- [ ] Run `cargo test -p muelle app::mirrors::tests --locked`.
- [ ] Commit `apps/dock/src/app/mirrors.rs`.

### Task 4: Watchdog timeout & recovery invariants in `apps/dock/src/guard.rs`
- [ ] Add `ping_timeout_tolerates_modern_standby_wake` and `repeated_sleep_hang_and_recovery_cycles_emit_exact_transitions`.
- [ ] Run `cargo test -p muelle guard::tests --locked`.
- [ ] Commit `apps/dock/src/guard.rs`.

### Task 5: `-WithSymbols`, `Analyze-CrashDump.ps1`, full gate, push, and Segundo Cérebro sync
- [ ] Add `-WithSymbols` switch to `scripts/build-installer.ps1`.
- [ ] Create `scripts/Analyze-CrashDump.ps1` and verify on `muelle.exe.21168.dmp`.
- [ ] Commit scripts + plan doc.
- [ ] Run full verification gate (`fmt`, `clippy`, `test`, `Test-ComCallbackAbi.ps1`, `build-installer.ps1 -WithSymbols`).
- [ ] Push `origin main` and sync Segundo Cérebro.
