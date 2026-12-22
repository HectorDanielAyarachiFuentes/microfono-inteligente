# microfono-inteligente (Rust Workspace)

Workspace completo en **Rust** para dictado por voz y asistente rápido:

- **[`quick-write-windows`](quick-write-windows/README.md):** aplicación nativa de Windows (binario único sin consola ni Python) con **Google Gemini API** y **Whisper local (`whisper-rs` / `whisper.cpp` + Silero VAD)**.
- **[`qw-bridge`](crates/qw-bridge/):** puente Linux para usar Quick Write de Claude Desktop en aplicaciones Wayland sobre Hyprland.
- **[`qw-core`](crates/qw-core/):** máquina de estados compartida (`hold`, `double-tap`, cancelación con `Esc`) y limpieza de transcripciones.
- **[`x11-trace`](tools/x11-trace/):** utilidad Linux para inspeccionar tráfico X11 de teclado.

---

## quick-write-hyprland (`qw-bridge` en Linux)

Claude Desktop's quick write lets you hold a key, talk, and get the text typed at your cursor. On Linux it only works in X11 sessions, so `qw-bridge` makes it work in Wayland apps on Hyprland.

Hold right shift in any app, talk, and let go. Double-tap goes hands-free (tap once to stop), and you can switch windows while you talk. Escape cancels. Terminals are opt-in.

### Install (Linux / Hyprland)

You need Rust (`cargo`), Hyprland with the Lua config, and Claude Desktop 19.28495.0 or newer on a plan with quick write.

```sh
./install.sh
```

The script compiles `qw-bridge` with `cargo build --release -p qw-bridge`, installs `ydotool` and `wl-clipboard` if missing (Arch only), adds you to the `input` group, and hooks the bridge into your Hyprland config. Then:

1. Log out and back in if you were just added to `input`.
2. Restart Claude Desktop so it runs through the wrapper.
3. In Settings > Desktop app, turn on Quick write > Dictate anywhere and set the Dictate key to right ctrl.

To update, `git pull` and run `./install.sh` again.

### Config (`qw-bridge`)

Edit `~/.config/qw-bridge/config.toml`, then run `./install.sh` again to restart the bridge.

```toml
[[trigger]]
hold = "right-shift"   # the key you hold
sends = "right-ctrl"   # quick write's Dictate key in Claude Desktop
delay = 0.25           # seconds held alone before it counts
```

`hold` can be left/right `ctrl`, `shift`, `alt` or `super`, or `caps-lock`, `menu`, `insert`, `pause`, `scroll-lock` and `f1` to `f12`. `sends` has to be `right-ctrl`, `right-shift` or `right-alt`, and it can't be the same key as `hold`.

### If it stops working

Check that the bridge is running (`pgrep -x qw-bridge`) and Claude Desktop started through the wrapper (`pgrep -af ozone-platform=x11`). Logs go to `$XDG_RUNTIME_DIR/qw-bridge.log`. [HOW-IT-WORKS.md](HOW-IT-WORKS.md) covers what the bridge does and how to track down what changed.

## Tests

```sh
cargo test --workspace
```

## License

MIT
