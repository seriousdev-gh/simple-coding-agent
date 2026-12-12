# third-party

Vendored dependencies patched locally until upstream releases a fix.

## winit (0.30.13 + keyboard-layout-switch freeze fixes)

`winit/` is the unmodified crates.io `winit 0.30.13` with **one** local
change in
`src/platform_impl/windows/event_loop.rs`: the `WM_INPUTLANGCHANGEREQUEST`
/ `WM_INPUTLANGCHANGE` branches (right after `WM_IME_SETCONTEXT`).

Why: any winit 0.30.x app on Windows freezes (main thread parked, 0 % CPU,
window "Not Responding") when a keyboard-layout switcher (Punto Switcher,
Switchy, Mahou-style tools, IME switchers) changes the layout for a
winit window. Two messages are involved:

- `WM_INPUTLANGCHANGE` — unhandled in 0.30.x; refreshing `LAYOUT_CACHE`
  here fixes the Punto-class freeze (upstream rust-windowing/winit
  commit `fb78ecbb0364`, PR #4582, merged to master 2026-06-14, never
  released on the 0.30.x line).
- `WM_INPUTLANGCHANGEREQUEST` — the Switchy/Mahou-class freeze: the tool
  sends it and blocks in `SendMessage` waiting for the answer;
  `DefWindowProc`'s default handling (and `ActivateKeyboardLayout`
  itself) notifies the other windows with further blocking `SendMessage`
  calls whose target (the blocked switcher, or a hidden helper window on
  a waiting thread) can never reply. Captured stacks look like
  `public_window_callback_inner -> DefWindowProcW -> SendMessageW`.
  The local change answers the request immediately and defers the
  activation to a posted `WM_INPUTLANGCHANGE` (HKL may arrive in either
  wparam or lparam; raw HKLs not loaded in the process fall back to
  `LoadKeyboardLayoutW` on the high-word LANGID). For `HKL_NEXT`/`HKL_PREV`
  (what Switchy sends on CapsLock) `ActivateKeyboardLayout` only cycles
  layouts already loaded in the calling thread - it fails on a fresh
  one-layout thread while `DefWindowProc` succeeds by consulting the
  user's installed list - so a `HKCU\Keyboard Layout\Preload` cycle
  replicates the language-bar order. Same approach as
  FreeCAD#9472 / QTBUG-59889 and photocraft#9219. Upstream tracking:
  rust-windowing/winit#4857 (REQUEST half; the CHANGE half is
  winit#4582, merged to master but unreleased on 0.30.x).

Wiring: `[patch.crates-io] winit = { path = "third-party/winit" }` in the
workspace `Cargo.toml`. eframe/egui-winit/accesskit_winit require
`winit ^0.30`, and the fixes were never released on the 0.30.x line
(latest published is still 0.30.13).

Removal plan: delete this directory and the `[patch.crates-io]` section once
a published winit containing `fb78ecbb0364` (plus a REQUEST fix upstream, if
one ever lands) satisfies eframe's constraint.

## egui (0.37.0 + text-selection fixes)

`egui/` is the crates.io `egui 0.37.0` with local changes in THREE files, all
about text selection; wired as `[patch.crates-io] egui = { path =
"third-party/egui" }` in the workspace `Cargo.toml`:

- `src/text_selection/label_text_selection.rs` — three fixes, each marked
  `LOCAL FIX (myharness)` / `LOCAL (myharness)` in the file: a selection whose
  drag ends past a run's edge copies nothing instead of the whole following run
  (upstream emilk/egui#9184); Ctrl+A while a focusable input holds keyboard
  focus no longer also selects the chat label under it; and a label scrolled
  out of the viewport keeps its selection bookkeeping alive, so `on_end_pass`
  does not deselect everything just because an endpoint left the visible area
  (upstream emilk/egui#9191).
- `src/widgets/label.rs` — the caller half of the offscreen fix: the
  bookkeeping pass runs even when the label is not visible; painting stays
  behind the visibility gate.
- `src/containers/scene.rs` — `#[allow(deprecated)]` on one `std::f32::EPSILON`
  use: rustc 1.99 flags the const item when the crate builds through cargo, and
  the fork must stay warning-free.

The published `.crate` ships NO license file (checked 0.37.0, 0.31.1, 0.38.0);
`LICENSE-MIT` / `LICENSE-APACHE` in this directory are the upstream repo's at
tag `0.37.0` — the package manifest says `license = "MIT OR Apache-2.0"`.

Removal plan: delete this directory and the `[patch.crates-io]` entry once a
published egui contains the selection fixes.
