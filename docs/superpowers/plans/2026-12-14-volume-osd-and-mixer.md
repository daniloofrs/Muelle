# Phase 1 Implementation Plan: Apple Volume OSD + Output Selector + Per-App Mixer

> **For agentic workers:** Executed in Native mode task-by-task.

**Goal:** Substituir o flyout stock de volume do Windows 11 por um OSD Liquid Glass próprio estilo Apple e evoluir o popover `Island::Volume` com seletor de saída de áudio e mixer por aplicativo.

**Architecture:**
1. Hook `WH_KEYBOARD_LL` dedicado em `crates/muelle-shell/src/volume_keys.rs` intercepta `VK_VOLUME_UP/DOWN/MUTE`, consome o evento antes do `explorer.exe` e posta `VOLUME_KEY_EVENT` (`WM_APP + 56`) para a thread UI.
2. Janela overlay independente *click-through* (`apps/dock/src/volume_osd.rs`) desenha a pílula Liquid Glass no monitor ativo com auto-hide em 1,4s (`VOLUME_OSD_TIMER = 15`).
3. Backend WASAPI (`crates/muelle-shell/src/audio_sessions.rs`) enumera e controla volumes individuais por PID.
4. `apps/dock/src/menubar/volume_panel.rs` evolui `Island::Volume` para painel Liquid Glass com slider horizontal mestre, seletor de saída e mixer por app.

**Tech Stack:** Rust (`windows` crate), Core Audio / WASAPI (`IAudioSessionManager2`, `ISimpleAudioVolume`), `WH_KEYBOARD_LL`, DirectComposition + Direct2D Liquid Glass.

## Review Focus
1. Hook `WH_KEYBOARD_LL` nunca chama COM/WASAPI dentro do callback; apenas `PostMessageW` e consome keydown + keyup de `VK_VOLUME_*`.
2. `step_volume` faz clamp `0..=100` e desmuta ao subir volume (ou baixar > 0).
3. Janela do OSD usa `WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST` + `SW_SHOWNOACTIVATE` para nunca roubar foco.
4. Sessões WASAPI ignoram `AudioSessionStateExpired`, agrupam múltiplos streams do mesmo PID e tratam `pid == 0` como `"System Sounds"`.
5. `Drop` do hook envia `WM_QUIT` e aguarda `join` para `UnhookWindowsHookEx` limpo.
