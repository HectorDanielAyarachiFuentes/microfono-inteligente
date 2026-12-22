# quick-write-hyprland


https://github.com/user-attachments/assets/9c0778ee-d53c-4d80-917e-f9cb952b4f92


Claude Desktop's quick write lets you hold a key, talk, and get the text typed at your cursor. On Linux it only works in X11 sessions, so I made it work in Wayland apps on Hyprland.

Hold right shift in any app, talk, and let go. Double-tap goes hands-free (tap once to stop), and you can switch windows while you talk. Escape cancels. Terminals are opt-in.

Only dictation works. "Write for me" and typed requests don't. This is unofficial, has nothing to do with Anthropic, and relies on Claude Desktop 19.28495's internals, so an update can break it.

## Install

You need Hyprland with the Lua config and Claude Desktop 19.28495.0 or newer on a plan with quick write. I use Hyprland 0.56.2 and the `claude-desktop` AUR package.

```sh
git clone https://github.com/ObayM/quick-write-hyprland && cd quick-write-hyprland && ./install.sh
```

The script installs what's missing (Arch only), adds you to the `input` group, and hooks the bridge into your Hyprland config. Then:

1. Log out and back in if you were just added to `input`.
2. Restart Claude Desktop so it runs through the wrapper.
3. In Settings > Desktop app, turn on Quick write > Dictate anywhere and set the Dictate key to right ctrl.

To update, `git pull` and run `./install.sh` again.

Being in `input` lets any program you run read every keyboard. The bridge only looks for the trigger key and doesn't store or send anything. Dictations go through the clipboard, so a clipboard manager will keep a copy.

<details>
<summary>Installing by hand</summary>

1. Install Python 3.11+, `python-xlib`, `ydotool`, and `wl-clipboard`. Start `ydotoold` (`systemctl --user enable --now ydotool` on Arch), add yourself to `input`, and log back in.
2. Put the bridge and wrapper in `~/.local/bin`, which must come before `/usr/bin` in your PATH:

   ```sh
   install -Dm755 qw-bridge ~/.local/bin/qw-bridge
   install -Dm755 claude-desktop-x11 ~/.local/bin/claude-desktop
   ```

3. Add the contents of `hyprland.lua` to your Hyprland config.
4. Copy `config.example.toml` to `~/.config/qw-bridge/config.toml`.
5. Start the bridge: `qw-bridge 2>"$XDG_RUNTIME_DIR/qw-bridge.log" &`

</details>

<details>
<summary>Uninstalling</summary>

```sh
pkill -f 'python3 [^ ]*qw-bridge'
rm ~/.local/bin/qw-bridge ~/.local/bin/claude-desktop ~/.config/hypr/qw-bridge.lua
rm -r ~/.config/qw-bridge
```

Remove the `dofile(...)` line at the end of `~/.config/hypr/hyprland.lua` and restart Claude Desktop.

</details>

## Config

Edit `~/.config/qw-bridge/config.toml`, then run `./install.sh` again to restart the bridge.

```toml
[[trigger]]
hold = "right-shift"   # the key you hold
sends = "right-ctrl"   # quick write's Dictate key in Claude Desktop
delay = 0.25           # seconds held alone before it counts
```

`hold` can be left/right `ctrl`, `shift`, `alt` or `super`, or `caps-lock`, `menu`, `insert`, `pause`, `scroll-lock` and `f1` to `f12`. `sends` has to be `right-ctrl`, `right-shift` or `right-alt`, and it can't be the same key as `hold`.

`delay` keeps a key you type with from starting a dictation on every tap. Set it to `0` for a dedicated key (double-tap needs it above `0`). You can add more `[[trigger]]` blocks, and `dictate_in_terminals = true` turns on terminals.

The trigger key still reaches the app you're in, so shift with a shortcut still fires that shortcut. Inside Claude Desktop's own window, use quick write's own key.

## If it stops working

Check that the bridge is running (`pgrep -af qw-bridge`) and Claude Desktop started through the wrapper (`pgrep -af ozone-platform=x11`). Logs go to `$XDG_RUNTIME_DIR/qw-bridge.log`, where a working dictation looks like this:

```
hold down 105 ok ok
hold up 105 ok
pasted 47 bytes into google-chrome
```

`X never saw the press` usually means `hold` and `sends` are the same key. If the log looks fine and nothing happens, a Claude Desktop update probably changed how quick write listens. [HOW-IT-WORKS.md](HOW-IT-WORKS.md) covers what the bridge does and how to track down what changed.

## License

MIT
