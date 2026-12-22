//! X11 keyboard traffic tracer (Rust replacement for `tools/x11-trace.py`).

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("x11-trace is Linux-only (intercepts /tmp/.X11-unix/X* sockets).");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use rustix::fs::unlink;
    use rustix::net::{
        recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    };
    use std::collections::HashSet;
    use std::io::{IoSlice, IoSliceMut, Write};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};
    use x11rb::protocol::xproto::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    const WATCH: &[u32] = &[9, 37, 50, 62, 64, 105, 108];

    fn sock_path(name: &str) -> PathBuf {
        PathBuf::from(format!("/tmp/.X11-unix/X{}", name.trim_start_matches(':')))
    }

    fn out(cid: usize, msg: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() % 86400;
        println!(
            "{:02}:{:02}:{:02}.{:03} c{cid} {msg}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60,
            now.subsec_millis()
        );
    }

    fn kc(k: u32) -> String {
        if WATCH.contains(&k) {
            k.to_string()
        } else {
            "other".to_string()
        }
    }

    fn u16_le(b: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([b[off], b[off + 1]])
    }

    fn u32_le(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    }

    fn handle_request(
        cid: usize,
        xi_op: u8,
        xtest_op: u8,
        seen: &Mutex<HashSet<(usize, u8)>>,
        op: u8,
        data: u8,
        body: &[u8],
    ) {
        if op == xi_op {
            if data == 46 && body.len() >= 8 {
                let win = u32_le(body, 0);
                let num = u16_le(body, 4) as usize;
                let mut off = 8;
                for _ in 0..num {
                    if off + 4 > body.len() {
                        break;
                    }
                    let dev = u16_le(body, off);
                    let mlen = u16_le(body, off + 2) as usize * 4;
                    off += 4;
                    if off + mlen > body.len() {
                        break;
                    }
                    let mut mask_bits = Vec::new();
                    for b in 0..40usize {
                        let byte_i = b / 8;
                        if byte_i < mlen && (body[off + byte_i] >> (b % 8)) & 1 == 1 {
                            mask_bits.push(b);
                        }
                    }
                    off += mlen;
                    out(
                        cid,
                        &format!("XISelectEvents win 0x{win:x} dev {dev} evtypes {mask_bits:?}"),
                    );
                }
            } else if data == 54 && body.len() >= 23 {
                let win = u32_le(body, 4);
                let detail = u32_le(body, 12);
                let dev = u16_le(body, 16);
                let gtype = body[22];
                out(
                    cid,
                    &format!("XIPassiveGrabDevice win 0x{win:x} detail {detail} dev {dev} type {gtype}"),
                );
            } else if seen.lock().unwrap().insert((cid, data)) {
                out(cid, &format!("XInput request, minor opcode {data}"));
            }
        } else if op == xtest_op && data == 2 && body.len() >= 2 {
            out(
                cid,
                &format!("XTEST FakeInput type {} detail {}", body[0], kc(body[1] as u32)),
            );
        } else if op == 33 && body.len() >= 7 {
            let win = u32_le(body, 0);
            let mods = u16_le(body, 4);
            let key = body[6];
            out(
                cid,
                &format!("GrabKey win 0x{win:x} mods 0x{mods:x} key {key}"),
            );
        } else if op == 42 && body.len() >= 4 {
            out(cid, &format!("SetInputFocus 0x{:x}", u32_le(body, 0)));
        } else if op == 44 {
            out(cid, "QueryKeymap");
        }
    }

    fn handle_event(cid: usize, xi_op: u8, p: &[u8]) {
        let t = p[0] & 0x7F;
        if t == 35 && p[1] == xi_op && p.len() >= 22 {
            let ev = u16_le(p, 8);
            if ev == 13 || ev == 14 {
                let dev = u16_le(p, 10);
                let detail = u32_le(p, 12);
                let src = u16_le(p, 20);
                out(
                    cid,
                    &format!(
                        "<- raw key {} {} dev {dev} source {src}",
                        if ev == 13 { "press" } else { "release" },
                        kc(detail)
                    ),
                );
            } else if (ev == 2 || ev == 3) && p.len() >= 54 {
                let dev = u16_le(p, 10);
                let detail = u32_le(p, 12);
                let src = u16_le(p, 52);
                out(
                    cid,
                    &format!(
                        "<- XI key {} {} dev {dev} source {src}",
                        if ev == 2 { "press" } else { "release" },
                        kc(detail)
                    ),
                );
            }
        } else if t == 2 || t == 3 {
            out(
                cid,
                &format!(
                    "<- core key {} {}",
                    if t == 2 { "press" } else { "release" },
                    kc(p[1] as u32)
                ),
            );
        }
    }

    fn parse_requests(
        cid: usize,
        xi_op: u8,
        xtest_op: u8,
        seen: &Mutex<HashSet<(usize, u8)>>,
        buf: &mut Vec<u8>,
        setup: &mut bool,
    ) {
        if *setup {
            if buf.len() < 12 {
                return;
            }
            let n = u16_le(buf, 6) as usize;
            let dl = u16_le(buf, 8) as usize;
            let total = 12 + ((n + 3) & !3) + ((dl + 3) & !3);
            if buf.len() < total {
                return;
            }
            buf.drain(..total);
            *setup = false;
        }
        while buf.len() >= 4 {
            let op = buf[0];
            let data = buf[1];
            let mut ln = u16_le(buf, 2) as usize;
            let mut hdr = 4usize;
            if ln == 0 {
                if buf.len() < 8 {
                    return;
                }
                ln = u32_le(buf, 4) as usize;
                hdr = 8;
            }
            let total = ln * 4;
            if buf.len() < total || total < hdr {
                return;
            }
            handle_request(cid, xi_op, xtest_op, seen, op, data, &buf[hdr..total]);
            buf.drain(..total);
        }
    }

    fn parse_events(cid: usize, xi_op: u8, buf: &mut Vec<u8>, setup: &mut bool) {
        if *setup {
            if buf.len() < 8 {
                return;
            }
            let total = 8 + u16_le(buf, 6) as usize * 4;
            if buf.len() < total {
                return;
            }
            buf.drain(..total);
            *setup = false;
        }
        while buf.len() >= 32 {
            let t = buf[0] & 0x7F;
            let mut total = 32usize;
            if t == 1 || t == 35 {
                total += u32_le(buf, 4) as usize * 4;
            }
            if buf.len() < total {
                return;
            }
            if t != 1 {
                handle_event(cid, xi_op, &buf[..total]);
            }
            buf.drain(..total);
        }
    }

    fn pump(cid: usize, src: UnixStream, mut dst: UnixStream, is_req: bool, xi_op: u8, xtest_op: u8, seen: &Mutex<HashSet<(usize, u8)>>) {
        let mut buf = Vec::new();
        let mut setup = true;
        let mut data_buf = vec![0u8; 65536];
        let mut cmsg_space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(32))];

        loop {
            let mut iov = [IoSliceMut::new(&mut data_buf)];
            let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
            let Ok(res) = recvmsg(src.as_fd(), &mut iov, &mut anc, RecvFlags::empty()) else {
                break;
            };
            if res.bytes == 0 {
                break;
            }
            let chunk = &data_buf[..res.bytes];
            let mut fds: Vec<OwnedFd> = Vec::new();
            for msg in anc.drain() {
                if let RecvAncillaryMessage::ScmRights(iter) = msg {
                    fds.extend(iter);
                }
            }

            if !fds.is_empty() {
                let borrowed: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
                let mut send_space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(32))];
                let mut sand = SendAncillaryBuffer::new(&mut send_space);
                sand.push(SendAncillaryMessage::ScmRights(&borrowed));
                let siov = [IoSlice::new(chunk)];
                if sendmsg(dst.as_fd(), &siov, &mut sand, SendFlags::empty()).is_err() {
                    break;
                }
            } else if dst.write_all(chunk).is_err() {
                break;
            }

            buf.extend_from_slice(chunk);
            if is_req {
                parse_requests(cid, xi_op, xtest_op, seen, &mut buf, &mut setup);
            } else {
                parse_events(cid, xi_op, &mut buf, &mut setup);
            }
        }
        let _ = src.shutdown(std::net::Shutdown::Both);
        let _ = dst.shutdown(std::net::Shutdown::Both);
    }

    pub fn run() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.len() != 2 {
            eprintln!("Usage: x11-trace <real_display> <trace_display>");
            std::process::exit(1);
        }
        let (real, mine) = (&args[0], &args[1]);
        let (conn, _) = RustConnection::connect(Some(real)).expect("Failed connecting to real X display");
        let xi_op = conn
            .query_extension(b"XInputExtension")
            .unwrap()
            .reply()
            .unwrap()
            .major_opcode;
        let xtest_op = conn
            .query_extension(b"XTEST")
            .unwrap()
            .reply()
            .unwrap()
            .major_opcode;
        drop(conn);

        let mine_path = sock_path(mine);
        let _ = unlink(&mine_path);
        let srv = UnixListener::bind(&mine_path).expect("Failed binding trace X11 socket");
        let seen: &'static Mutex<HashSet<(usize, u8)>> = Box::leak(Box::new(Mutex::new(HashSet::new())));

        let mut cid = 0usize;
        for client in srv.incoming().flatten() {
            cid += 1;
            let Ok(server) = UnixStream::connect(sock_path(real)) else {
                continue;
            };
            out(cid, "connected");
            let c2 = client.try_clone().unwrap();
            let s2 = server.try_clone().unwrap();
            thread::spawn(move || pump(cid, client, server, true, xi_op, xtest_op, seen));
            thread::spawn(move || pump(cid, s2, c2, false, xi_op, xtest_op, seen));
        }
    }
}

#[cfg(target_os = "linux")]
fn main() {
    linux_impl::run();
}
