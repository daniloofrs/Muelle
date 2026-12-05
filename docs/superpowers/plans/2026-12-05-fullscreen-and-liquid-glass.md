# Fullscreen Multi-Monitor + Real Direct2D Liquid Glass Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** (1) Hide the dock and menu bar on any display hosting a fullscreen video/app even when focus moves to another monitor or fractional DPI varies by ±1px; (2) replace the raw `HostBackdropBrush` + stacked gradient bands of `LiquidGlass` with a real Direct2D effect graph (`GaussianBlur(HARD)` -> `Saturation` -> `Composite(SOURCE_OVER, Flood(tint))`) and diagonal specular rim.

**Architecture:** Two independent subsystems: `muelle_shell::tracker::screen_has_fullscreen` (Z-order per-display check) and `apps/dock/src/gfx/liquid_glass.rs` (`IGraphicsEffectD2D1Interop` + `CreateEffectFactory`), wired into `Theme::fills_on` and `Gfx::refresh_backdrops`.

**Tech Stack:** Rust 2024, `windows 0.62` (`Graphics_Effects`, `Win32_System_WinRT_Graphics_Direct2D`, `Win32_Graphics_Direct2D`, `UI_Composition`), PowerShell CI guardrails.

## Global Constraints
- Rust edition `2024`, `clippy::perf = "deny"`, no `unwrap()`/`expect()` in non-test code.
- Pass `scripts/Test-ComCallbackAbi.ps1` (no `VARIANT`/`PROPVARIANT` in `#[implement]` callbacks).
- Preserve solid fallback when `look.glass == false`.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace --locked` must pass.

---

### Task 1: Multi-monitor Z-order fullscreen detection
- [ ] Add `rect_matches_screen`, `rects_intersect`, ±1px DPI tolerance in `fills_screen`, and `pub fn screen_has_fullscreen(screen: RECT) -> bool` in `crates/muelle-shell/src/tracker.rs`.
- [ ] Switch `foreground_is_fullscreen` callers in `visibility.rs`, `mirrors.rs`, `preferences.rs` to `screen_has_fullscreen`.
- [ ] Verify with `cargo test -p muelle-shell tracker --locked` and `cargo test -p muelle --locked`, then commit.

### Task 2: Direct2D Liquid Glass effect graph (`apps/dock/src/gfx/liquid_glass.rs`)
- [ ] Add `Graphics_Effects` and `Win32_System_WinRT_Graphics_Direct2D` to `apps/dock/Cargo.toml`.
- [ ] Create `apps/dock/src/gfx/liquid_glass.rs` (`GaussianBlurEffect`, `SaturationEffect`, `FloodEffect`, `CompositeEffect`, `Gfx::liquid_glass_brush`) and unit tests.
- [ ] Verify with `cargo test -p muelle gfx::liquid_glass --locked`, `-- --ignored`, and `.\scripts\Test-ComCallbackAbi.ps1`, then commit.

### Task 3: Rebind `CompositionEffectBrush` in `apps/dock/src/gfx/backdrop.rs`
- [ ] Update `Gfx::refresh_backdrops` to refresh `CompositionEffectBrush` via `SetSourceParameter(BACKDROP_PARAM, ...)`.
- [ ] Add test and verify `cargo test -p muelle gfx::backdrop --locked -- --ignored`, then commit.

### Task 4: Integrate `liquid_glass_brush` and OS26 diagonal specular rim in `apps/dock/src/scene.rs`
- [ ] Replace `LENS_COATING` with `gfx.liquid_glass_brush` and OS26 diagonal specular rim in `scene.rs`.
- [ ] Update `material_tests.rs` and `menu.rs` tests, verify native tests (`-- --ignored`), then commit.

### Task 5: Full gate, build `-WithSymbols`, push, and Segundo Cérebro sync
- [ ] Commit plan doc, run full gate + `build-installer.ps1 -WithSymbols`, push `origin main`, and sync Segundo Cérebro.
