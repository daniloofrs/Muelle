# Implementation Plan: Dock on Every Display (`dock_all_displays`) in Muelle

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Permitir exibir o Dock do Muelle simultaneamente em todos os monitores conectados (com reserva de `AppBar`, hover/magnificação, cliques, menus e *fullscreen/smart-hide* independentes por tela), controlado por uma opção em Configurações → Dock.

**Architecture:** Manter `App` como coordenador único do estado compartilhado (`roster`, `tracker`, `windows`, `entries`, `assets`, `bounces`, `menubar`) e adicionar `mirrors: Vec<DockMirror>` em `apps/dock/src/app/mirrors.rs` (mesmo padrão de `MenuBar.mirrors`). Cada `DockMirror` possui seu par `(visual, input)` com classe Win32 própria (`MuelleDockMirror`), `DesktopWindowTarget`, `AppBar`, `Stage`/`Scene` e springs (`amount`, `slide`) independentes, preservando 100% o comportamento atual quando `dock_all_displays == false`.

**Tech Stack:** Rust (edition 2024, `windows` 0.62, DirectComposition, Win32 AppBar), TypeScript / React / Vite / Tauri v2 (`apps/settings`), NSIS (`scripts/build-installer.ps1`).

## Global Constraints
- Rust edition 2024; respect workspace lints (`clippy::perf = "deny"`, avoid `unwrap()`/`expect()` in non-test code).
- `crates/muelle-config/src/lib.rs` uses `#[serde(rename_all = "camelCase")]`: `dock_all_displays: bool` <-> `dockAllDisplays?: boolean`, default `false` (`#[serde(default)]`).
- Mirror dock windows MUST use a separate Win32 window class `DOCK_MIRROR_CLASS = w!("MuelleDockMirror")` so `FindWindowW(DOCK_WINDOW_CLASS, ...)` always resolves ONLY the primary dock window (preserving `muelle --quit`, `measure.ps1`, and settings reload).
- Zero overhead / identical behavior when `dock_all_displays == false` (`self.mirrors` stays empty).

## Review Focus
1. **Mixed DPI monitors:** `prepare_assets()` renders bitmaps at `max_display_scale`, while each `DockMirror` computes `Metrics` and `Stage` at its own scale.
2. **Monitor hotplug / `Win+P`:** `sync_dock_mirrors()` drops disconnected mirrors, calling `DestroyWindow` and releasing `AppBar` via `Drop`.
3. **Independent fullscreen / smart-hide:** Fullscreen on secondary monitor hides only that monitor's mirror.
4. **Backwards compatibility:** `dock_all_displays == false` or single monitor keeps `mirrors` empty and preserves `EdgeWatch` + `dock_monitor`.
5. **Mirror clicks, menus, previews:** Coordinates and anchors come from the clicked mirror's `Stage`.

---

## Tasks
- [ ] Task 1: Config Schema (`crates/muelle-config/src/lib.rs`, `apps/settings/src/config.ts`)
- [ ] Task 2: Settings UI Toggle & i18n (`apps/settings/src/App.tsx`, `i18n.ts`, `i18n/*.json`)
- [ ] Task 3: `DockMirror` Lifecycle, Layout, and Rendering (`apps/dock/src/app/mirrors.rs`, `app.rs`, `lifecycle.rs`, `rendering.rs`, `preferences.rs`)
- [ ] Task 4: Mirror Interaction, Clicks/Menus, and Per-Monitor Visibility (`mirrors.rs`, `visibility.rs`, `input.rs`, `menus.rs`, `activation.rs`)
- [ ] Task 5: Full Verification, Release Build, NSIS Installer & Segundo Cérebro Sync
