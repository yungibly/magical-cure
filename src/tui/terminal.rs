//! Setting the terminal up, asking for its colours, and leaving it as it was.

use super::surface::Depth;
use super::theme::{depth_from, light_from, Rgb, Theme};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// Other screen, no cursor, clicks and wheel but not every movement, pastes as
// pastes, title.
const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[22;0t\x1b]2;cure\x07";
const LEAVE: &str = "\x1b[?2004l\x1b[?1006l\x1b[?1000l\x1b[23;0t\x1b[0m\x1b[?25h\x1b[?1049l";

/// How long to wait for the terminal to say what its colours are. All but the
/// oldest answer the last question at once, so this is rarely used up.
const PATIENCE: Duration = Duration::from_millis(250);

static OPEN: AtomicBool = AtomicBool::new(false);
static ENDING: AtomicBool = AtomicBool::new(false);
static CONTINUED: AtomicBool = AtomicBool::new(false);

pub struct Terminal {
    colours: Colours,
    /// While an answer that came too late runs past as if it were typed.
    stray: Option<Instant>,
}

#[derive(Default)]
struct Colours {
    ground: Option<Rgb>,
    fg: Option<Rgb>,
    /// Keys pressed while waiting for the answer.
    typed: Vec<u8>,
}

pub enum Signal {
    End,
    Continued,
}

impl Terminal {
    pub fn open() -> io::Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::other("this is not a terminal; try `cure ls`"));
        }
        restore_on_panic();
        listen_for_signals();
        let mut term = Terminal { colours: Colours::default(), stray: None };
        enter()?;
        if depth() > Depth::Ansi16 || std::env::var_os("COLORFGBG").is_none() {
            term.colours = ask_colours();
        }
        Ok(term)
    }

    pub fn theme(&self) -> Theme {
        let c = &self.colours;
        if let Some(ground) = c.ground {
            let light = Theme::on(Depth::True, ground, ground).light;
            let usual = if light { (40, 40, 46) } else { (222, 222, 226) };
            return Theme::on(depth(), ground, c.fg.unwrap_or(usual));
        }
        let light = std::env::var("COLORFGBG").ok().and_then(|v| light_from(&v));
        Theme::new(depth(), light.unwrap_or(false))
    }

    /// What was typed before the first screen.
    pub fn typed(&mut self) -> Vec<KeyEvent> {
        keys_in(&std::mem::take(&mut self.colours.typed))
    }

    /// An answer that comes after our patience ended looks like alt+] and a lot
    /// of letters. Those are not keys.
    pub fn is_stray(&mut self, key: &KeyEvent) -> bool {
        if let Some(since) = self.stray {
            let ends = matches!(key.code, KeyCode::Char('\\')) && key.modifiers.contains(KeyModifiers::ALT)
                || matches!(key.code, KeyCode::Char('g')) && key.modifiers.contains(KeyModifiers::CONTROL);
            let over = since.elapsed() > Duration::from_millis(300);
            if ends || over {
                self.stray = None;
            }
            return !over;
        }
        if key.code == KeyCode::Char(']') && key.modifiers.contains(KeyModifiers::ALT) {
            self.stray = Some(Instant::now());
            return true;
        }
        false
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        leave();
        // From here on ctrl+c means now, even if we are still finishing something.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    }
}

/// Take the screen over, again if need be.
pub fn enter() -> io::Result<()> {
    // While we were stopped the shell has set its own mode. crossterm does not know
    // that, and would leave it so.
    disable_raw_mode()?;
    enable_raw_mode()?;
    OPEN.store(true, Ordering::Relaxed);
    let mut out = io::stdout().lock();
    out.write_all(ENTER.as_bytes())?;
    out.flush()
}

pub fn leave() {
    if OPEN.swap(false, Ordering::Relaxed) {
        let mut out = io::stdout();
        let _ = out.write_all(LEAVE.as_bytes());
        let _ = out.flush();
        let _ = disable_raw_mode();
    }
}

fn restore_on_panic() {
    let before = std::panic::take_hook();
    let screen = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        // A thread in the background must not write over a screen that goes on.
        if std::thread::current().id() == screen {
            leave();
            before(info);
        }
    }));
}

extern "C" fn on_signal(signal: libc::c_int) {
    let flag = if signal == libc::SIGCONT { &CONTINUED } else { &ENDING };
    flag.store(true, Ordering::Relaxed);
}

fn listen_for_signals() {
    let handler = on_signal as extern "C" fn(libc::c_int);
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGCONT] {
        // Safe: the handler only stores to an atomic.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}

/// Is there something to read? Waits at most this long. Once the terminal is closed
/// this is the end. It can also close between the two questions; the way crossterm
/// reads by default then looks for the next key forever, `use-dev-tty` does not.
pub fn poll(patience: Duration) -> io::Result<bool> {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // Rounded up, so that we do not go round and round in the last millisecond.
    let ms = patience.as_micros().div_ceil(1000).min(libc::c_int::MAX as u128) as libc::c_int;
    // SAFETY: one descriptor.
    let ready = unsafe { libc::poll(&mut fd, 1, ms) };
    if ready < 0 {
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            ENDING.store(true, Ordering::Relaxed);
            return Ok(false);
        }
    } else if ready > 0 {
        if fd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            ENDING.store(true, Ordering::Relaxed);
            return Ok(false);
        }
        if fd.revents & libc::POLLNVAL != 0 {
            // On macOS `/dev/tty` can report `POLLNVAL` to `poll(2)` even while open.
            // SAFETY: queries descriptor flags on fd 0.
            if unsafe { libc::fcntl(0, libc::F_GETFD) } < 0 {
                ENDING.store(true, Ordering::Relaxed);
                return Ok(false);
            }
            return crossterm::event::poll(patience.max(Duration::from_millis(1))).or_else(|_| {
                ENDING.store(true, Ordering::Relaxed);
                Ok(false)
            });
        }
    }
    // It also knows about a new size, which is a signal.
    // With no time at all it would not even look.
    crossterm::event::poll(Duration::from_millis(1)).or_else(|_| {
        ENDING.store(true, Ordering::Relaxed);
        Ok(false)
    })
}

pub fn signal() -> Option<Signal> {
    if ENDING.load(Ordering::Relaxed) {
        return Some(Signal::End);
    }
    CONTINUED.swap(false, Ordering::Relaxed).then_some(Signal::Continued)
}

/// Stop like any other program on ctrl+z. Returns when we are continued.
pub fn suspend() {
    // Safe: signals our own process group, as the terminal would.
    unsafe { libc::kill(0, libc::SIGTSTP) };
    CONTINUED.store(false, Ordering::Relaxed);
}

pub fn size() -> (usize, usize) {
    crossterm::terminal::size().map_or((80, 24), |(c, r)| (c as usize, r as usize))
}

fn depth() -> Depth {
    depth_from(|name| std::env::var(name).ok())
}

/// Put text on the clipboard, wherever the terminal is.
pub fn copy(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let n = part.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - part.len()));
        for i in 0..4 {
            let sign = SIGNS[(n >> (18 - 6 * i) & 63) as usize] as char;
            out.push(if i <= part.len() { sign } else { '=' });
        }
    }
    out
}

/// Ask for foreground and background, and then something every terminal
/// answers, so that we know when to stop waiting.
fn ask_colours() -> Colours {
    let mut out = io::stdout().lock();
    if out.write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c").and_then(|_| out.flush()).is_err() {
        return Colours::default();
    }
    let until = Instant::now() + PATIENCE;
    let mut got = Vec::new();
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match wait_stdin(left) {
            Some(true) => {}
            Some(false) => continue,
            None => break,
        }
        let mut buf = [0u8; 512];
        // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if n <= 0 {
            break;
        }
        got.extend_from_slice(&buf[..n as usize]);
        let (colours, all) = read_colours(&got);
        if all {
            return colours;
        }
    }
    read_colours(&got).0
}

/// Wait for stdin to become readable: `Some(true)` if ready, `Some(false)` on
/// `EINTR`, `None` on timeout or error.
#[cfg(target_os = "macos")]
fn wait_stdin(left: Duration) -> Option<bool> {
    // `select(2)` works on both PTYs and `/dev/tty` on macOS.
    // SAFETY: fd 0 is within `0..FD_SETSIZE`; `set` and `timeout` live through the call.
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        libc::FD_SET(0, &mut set);
        let mut timeout = libc::timeval {
            tv_sec: left.as_secs() as libc::time_t,
            tv_usec: left.subsec_micros() as libc::suseconds_t,
        };
        let ready = libc::select(1, &mut set, std::ptr::null_mut(), std::ptr::null_mut(), &mut timeout);
        if ready > 0 && libc::FD_ISSET(0, &set) {
            Some(true)
        } else if ready < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            Some(false)
        } else {
            None
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn wait_stdin(left: Duration) -> Option<bool> {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    let ms = left.as_micros().div_ceil(1000).min(libc::c_int::MAX as u128) as libc::c_int;
    // SAFETY: one descriptor.
    let ready = unsafe { libc::poll(&mut fd, 1, ms) };
    if ready > 0 && fd.revents & libc::POLLIN != 0 {
        Some(true)
    } else if ready < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
        Some(false)
    } else {
        None
    }
}

/// Pick the answers out of what came in; the rest was typed. True if the last
/// answer is there.
fn read_colours(bytes: &[u8]) -> (Colours, bool) {
    let mut out = Colours::default();
    let mut all = false;
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"\x1b]1") {
            let bell = rest.iter().position(|&b| b == 7).map(|n| (n, 1));
            let st = rest.windows(2).position(|w| w == b"\x1b\\").map(|n| (n, 2));
            let Some((n, len)) = bell.into_iter().chain(st).min() else { break };
            let answer = String::from_utf8_lossy(&rest[2..n]);
            match answer.split_once(';') {
                Some(("10", c)) => out.fg = parse_colour(c),
                Some(("11", c)) => out.ground = parse_colour(c),
                _ => {}
            }
            i += n + len;
        } else if rest.starts_with(b"\x1b[?") {
            let Some(n) = rest.iter().position(|b| b.is_ascii_alphabetic()) else { break };
            all |= rest[n] == b'c';
            i += n + 1;
        } else {
            out.typed.push(bytes[i]);
            i += 1;
        }
    }
    (out, all)
}

/// `rgb:1e1e/1e1e/2e2e`, with one to four digits each.
fn parse_colour(s: &str) -> Option<Rgb> {
    let s = s.strip_prefix("rgb:").or_else(|| s.strip_prefix("rgba:"))?;
    let mut parts = s.split('/').map(|p| {
        let max = (1u32 << (4 * p.len().min(4))) - 1;
        u32::from_str_radix(p, 16).ok().filter(|_| max > 0).map(|v| (v * 255 / max) as u8)
    });
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// The few keys somebody might press before anything is on the screen.
fn keys_in(bytes: &[u8]) -> Vec<KeyEvent> {
    let text = String::from_utf8_lossy(bytes);
    let mut rest = text.as_ref();
    let mut out = Vec::new();
    while let Some(c) = rest.chars().next() {
        let arrows = [("\x1b[A", KeyCode::Up), ("\x1b[B", KeyCode::Down), ("\x1b[C", KeyCode::Right), ("\x1b[D", KeyCode::Left)];
        if let Some((seq, code)) = arrows.into_iter().find(|(s, _)| rest.starts_with(s)) {
            out.push(KeyEvent::new(code, KeyModifiers::NONE));
            rest = &rest[seq.len()..];
            continue;
        }
        let key = match c {
            '\r' => Some((KeyCode::Enter, KeyModifiers::NONE)),
            '\t' => Some((KeyCode::Tab, KeyModifiers::NONE)),
            '\x03' => Some((KeyCode::Char('c'), KeyModifiers::CONTROL)),
            '\x1b' if rest.len() == 1 => Some((KeyCode::Esc, KeyModifiers::NONE)),
            c if !c.is_control() => Some((KeyCode::Char(c), KeyModifiers::NONE)),
            _ => None,
        };
        out.extend(key.map(|(code, mods)| KeyEvent::new(code, mods)));
        rest = &rest[c.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_picked_out_and_keys_are_kept() {
        let (c, all) = read_colours(b"j\x1b]10;rgb:cdcd/d6d6/f4f4\x1b\\\x1b]11;rgb:1e/1e/2e\x07k\x1b[?62;22cs");
        assert!(all);
        assert_eq!(c.fg, Some((0xcd, 0xd6, 0xf4)));
        assert_eq!(c.ground, Some((0x1e, 0x1e, 0x2e)));
        assert_eq!(c.typed, b"jks");
        let (c, all) = read_colours(b"\x1b]11;rgb:ffff/ff");
        assert!(!all && c.ground.is_none() && c.typed.is_empty());
    }

    #[test]
    fn early_keys() {
        let codes: Vec<_> = keys_in(b"j\x1b[B\rq").into_iter().map(|k| k.code).collect();
        assert_eq!(codes, [KeyCode::Char('j'), KeyCode::Down, KeyCode::Enter, KeyCode::Char('q')]);
    }

    #[test]
    fn a_late_answer_is_not_typed() {
        let mut t = Terminal { colours: Colours::default(), stray: None };
        let key = |c, m| KeyEvent::new(KeyCode::Char(c), m);
        assert!(!t.is_stray(&key('d', KeyModifiers::NONE)));
        assert!(t.is_stray(&key(']', KeyModifiers::ALT)));
        assert!(t.is_stray(&key('d', KeyModifiers::NONE)));
        assert!(t.is_stray(&key('g', KeyModifiers::CONTROL)));
        assert!(!t.is_stray(&key('d', KeyModifiers::NONE)));
    }

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"~/code"), "fi9jb2Rl");
    }
}
