# How it works

Quick write is off on Wayland because Claude Desktop checks `XDG_SESSION_TYPE`. The wrapper runs it on XWayland and sets that to `x11`, which is enough to switch it on. That gets you dictation inside Claude's own window and nowhere else, because an X11 app under XWayland can't see keys or windows that belong to Wayland apps. The bridge fills in each missing piece.

**The key.** Quick write listens for XInput2 raw key presses on the root window and ignores anything from the XTEST device, so plain fake input does nothing. When it sees a press it immediately asks the server whether that key is really held, and only starts after 400 ms. The bridge reads your keyboard from `/dev/input` (`evdev`) and has Hyprland deliver the key to a hidden X11 window with `send_key_state`. That shows up as a real raw press, but XWayland lets go of the key the instant Hyprland's delivery ends, so the "is it held" check fails. The fix is to grab the X server for a few milliseconds, let the press arrive, mark the key held through XTEST, and only then let quick write ask.

Hyprland won't deliver a key to an X11 window while that same key is physically down, which is why `hold` and `sends` have to be different keys.

The only keys passed on to X11 are the trigger, Escape and anything pressed in the first second of a hold (so quick write can cancel if you were just typing). On a real X11 desktop Claude Desktop would see all of your keys.

**The target.** Quick write decides where it's typing from `_NET_ACTIVE_WINDOW` and that window's class and PID. The hidden window poses as whatever Wayland window you have focused, and the bridge keeps X's active window and input focus pointed at it. Quick write refuses terminals by class, so with `dictate_in_terminals` on, the hidden window hides that it's a terminal and the paste uses Ctrl+Shift+V.

**The text.** Quick write looks for a text field over AT-SPI. Most Wayland apps don't expose one, so it gives up on typing and copies the dictation to the clipboard. The bridge watches for Claude Desktop taking the X11 clipboard right after a dictation, puts that text on the Wayland clipboard, sends Ctrl+V through `ydotool`, and restores your previous clipboard 1.5 seconds later.

**The popup.** Hyprland gives quick write's popup keyboard focus every time it appears, which pulls focus away from the app you're dictating into. The bridge switches on a window rule that blocks that while you dictate and switches it off 15 seconds after. If quick write ends up with nothing to type, it shows a card with a Copy button instead, so the bridge turns the rule off as soon as it's clear no text is coming and lets you click it. A second rule pins the popup and turns off blur and shadow for it. Unpinned, Hyprland leaves it invisible once you've switched workspaces while it was still open, and the blur draws a dark box around what is really a small pill.

## When an update breaks it

`tools/x11-trace` sits between Claude Desktop and the X server and prints its keyboard-related requests and events, which is how all of the above was worked out:

```sh
cargo run -p x11-trace -- :1 :7
XDG_SESSION_TYPE=x11 DISPLAY=:7 /usr/bin/claude-desktop --ozone-platform=x11
```
