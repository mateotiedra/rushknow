# Rust Core with Native Linux Layer-Shell UI

Rushknow targets Linux (Wayland/Hyprland) first, with Android and iOS planned later, and requires an unobtrusive always-on-top overlay that never steals keyboard focus from study slides. We split the application into a pure Rust domain and audio core (`rushknow-core`) and a native Linux UI (`rushknow-linux`) built with GTK4 and `gtk4-layer-shell`. This gives a true `wlr-layer-shell` overlay with zero compositor configuration and minimal memory footprint while keeping the core portable to mobile via FFI.

## Considered Options

- **Tauri 2 (Rust core + Web UI)**: Shares UI code across desktop and mobile, but lacks native `wlr-layer-shell` support on Wayland (requiring external Hyprland window rules or fragile patches), carries WebKitGTK memory overhead, and still requires native Swift code on iOS for out-of-app overlays (Live Activities or Picture in Picture).
- **Linux-only prototype (Python or Rust without core separation)**: Faster to start, but would require a rewrite of the domain and audio logic before targeting mobile.

## Consequences

- Each future mobile platform (Android, iOS) will need its own thin native UI over the shared Rust core, which is acceptable because Rushknow's UI is minimal.
- On Linux, the overlay can anchor and slide along any screen edge (defaulting to left middle) without stealing focus from slides, and supports lightweight CLI subcommands (`rushknow toggle`, `rushknow pause`) for optional compositor keybindings.
