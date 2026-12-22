#!/usr/bin/env python3
"""Logs the keyboard-related X11 traffic of whatever connects through it.

    tools/x11-trace.py :1 :7
    XDG_SESSION_TYPE=x11 DISPLAY=:7 /usr/bin/claude-desktop --ozone-platform=x11

This is how the bridge was worked out, and how to find what changed when a Claude Desktop update breaks it.
Only modifier and Escape keycodes are printed, everything else shows as "other".
"""
import os
import socket
import struct
import sys
import threading
import time

from Xlib import display

WATCH = {9, 37, 50, 62, 64, 105, 108}
seen = {}


def sock_path(name):
    return "/tmp/.X11-unix/X" + name.lstrip(":")


def out(cid, *a):
    t = time.time()
    print(time.strftime("%H:%M:%S", time.localtime(t)) + f".{int(t * 1000) % 1000:03d} c{cid}", *a, flush=True)


def kc(k):
    return k if k in WATCH else "other"


def request(cid, op, data, body):
    if op == XI:
        if data == 46:
            win, num = struct.unpack_from("<IH", body, 0)
            off = 8
            for _ in range(num):
                dev, mlen = struct.unpack_from("<HH", body, off)
                off += 4
                mask = int.from_bytes(body[off:off + mlen * 4], "little")
                off += mlen * 4
                out(cid, "XISelectEvents win", hex(win), "dev", dev, "evtypes", [b for b in range(40) if mask >> b & 1])
        elif data == 54:
            _, win, _, detail, dev, _, _, gtype = struct.unpack_from("<IIIIHHHB", body, 0)
            out(cid, "XIPassiveGrabDevice win", hex(win), "detail", detail, "dev", dev, "type", gtype)
        elif (cid, data) not in seen:
            seen[(cid, data)] = 1
            out(cid, "XInput request, minor opcode", data)
    elif op == XTEST and data == 2:
        out(cid, "XTEST FakeInput type", body[0], "detail", kc(body[1]))
    elif op == 33:
        win, mods, key = struct.unpack_from("<IHB", body, 0)
        out(cid, "GrabKey win", hex(win), "mods", hex(mods), "key", key)
    elif op == 42:
        out(cid, "SetInputFocus", hex(struct.unpack_from("<I", body, 0)[0]))
    elif op == 44:
        out(cid, "QueryKeymap")


def event(cid, p):
    t = p[0] & 0x7F
    if t == 35 and p[1] == XI:
        ev = struct.unpack_from("<H", p, 8)[0]
        if ev in (13, 14):
            dev, _, detail = struct.unpack_from("<HII", p, 10)
            src = struct.unpack_from("<H", p, 20)[0]
            out(cid, "<- raw key", "press" if ev == 13 else "release", kc(detail), "dev", dev, "source", src)
        elif ev in (2, 3):
            dev, _, detail = struct.unpack_from("<HII", p, 10)
            src = struct.unpack_from("<H", p, 52)[0]
            out(cid, "<- XI key", "press" if ev == 2 else "release", kc(detail), "dev", dev, "source", src)
    elif t in (2, 3):
        out(cid, "<- core key", "press" if t == 2 else "release", kc(p[1]))


def parse_requests(cid, buf, st):
    if st["setup"]:
        if len(buf) < 12:
            return
        n, dl = struct.unpack_from("<HH", buf, 6)
        total = 12 + (n + 3 & ~3) + (dl + 3 & ~3)
        if len(buf) < total:
            return
        del buf[:total]
        st["setup"] = False
    while len(buf) >= 4:
        op, data, ln = struct.unpack_from("<BBH", buf, 0)
        hdr = 4
        if ln == 0:
            if len(buf) < 8:
                return
            ln = struct.unpack_from("<I", buf, 4)[0]
            hdr = 8
        if len(buf) < ln * 4:
            return
        request(cid, op, data, bytes(buf[hdr:ln * 4]))
        del buf[:ln * 4]


def parse_events(cid, buf, st):
    if st["setup"]:
        if len(buf) < 8:
            return
        total = 8 + struct.unpack_from("<H", buf, 6)[0] * 4
        if len(buf) < total:
            return
        del buf[:total]
        st["setup"] = False
    while len(buf) >= 32:
        t = buf[0] & 0x7F
        total = 32
        if t in (1, 35):
            total += struct.unpack_from("<I", buf, 4)[0] * 4
        if len(buf) < total:
            return
        if t != 1:
            event(cid, bytes(buf[:total]))
        del buf[:total]


def pump(cid, src, dst, parse):
    buf, state = bytearray(), {"setup": True}
    try:
        while True:
            # DRI3 and MIT-SHM hand file descriptors over the socket, drop them and the client can't render
            data, fds, _, _ = socket.recv_fds(src, 1 << 16, 32)
            if not data:
                break
            if fds:
                socket.send_fds(dst, [data], fds)
                for fd in fds:
                    os.close(fd)
            else:
                dst.sendall(data)
            buf += data
            try:
                parse(cid, buf, state)
            except Exception as e:
                out(cid, "stopped decoding this connection:", repr(e))
                parse = lambda *a: None
    except OSError:
        pass
    for s in (src, dst):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


if len(sys.argv) != 3:
    raise SystemExit(__doc__)
real, mine = sys.argv[1], sys.argv[2]
d = display.Display(real)
XI = d.query_extension("XInputExtension").major_opcode
XTEST = d.query_extension("XTEST").major_opcode
d.close()
if os.path.exists(sock_path(mine)):
    os.unlink(sock_path(mine))
srv = socket.socket(socket.AF_UNIX)
srv.bind(sock_path(mine))
srv.listen(64)
cid = 0
while True:
    c, _ = srv.accept()
    cid += 1
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock_path(real))
    out(cid, "connected")
    threading.Thread(target=pump, args=(cid, c, s, parse_requests), daemon=True).start()
    threading.Thread(target=pump, args=(cid, s, c, parse_events), daemon=True).start()
