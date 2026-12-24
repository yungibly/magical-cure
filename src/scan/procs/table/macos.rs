//! Reading process information on macOS via `libproc` and `sysctl`.
//!
//! Pure parsers (`parse_procargs2`, `parse_xpc_service`) are kept free of
//! syscalls so their unit tests run on every platform.

#[cfg(target_os = "macos")]
use super::{Identity, Stat};
use super::{Hints, Slice};
#[cfg(target_os = "macos")]
use crate::model::{Epoch, ProcId};
#[cfg(target_os = "macos")]
use std::ffi::OsStr;
#[cfg(target_os = "macos")]
use std::fs;
#[cfg(target_os = "macos")]
use std::mem::{offset_of, size_of};
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "macos")]
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;

/// Parse the raw buffer returned by `sysctl([CTL_KERN, KERN_PROCARGS2, pid])`.
///
/// Layout (XNU `kern_sysctl.c`):
/// `[argc: i32][exec_path\0][\0 padding...][argv[0]\0 ... argv[argc-1]\0][env[0]\0 ...]`
///
/// Returns `(args, raw_environ)` where `raw_environ` is NUL-separated `KEY=VAL`
/// entries suitable for `parse_environ`. Interior empty arguments (`""`) are
/// preserved; malformed boundaries return what could be parsed safely without
/// leaking environment strings into `args`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_procargs2(raw: &[u8]) -> Option<(Vec<String>, Vec<u8>)> {
    if raw.len() < 4 {
        return None;
    }
    let argc = i32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    if argc < 0 {
        return None;
    }
    let argc = argc as usize;
    let mut rest = &raw[4..];

    // Saved executable path, NUL-terminated.
    let exec_end = rest.iter().position(|&b| b == 0)?;
    rest = &rest[exec_end + 1..];

    // Skip alignment NUL padding between exec_path and argv[0].
    let padding = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
    rest = &rest[padding..];

    // Read exactly `argc` NUL-terminated arguments. Do NOT skip consecutive NULs
    // here: an empty string argument (`""`) is represented as a single NUL byte.
    let mut args = Vec::with_capacity(argc.min(1024));
    for _ in 0..argc {
        let end = rest.iter().position(|&b| b == 0)?;
        args.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }

    // Remaining NUL-terminated entries are environment variables (each has `=`),
    // possibly preceded by stray NULs or followed by trailing NULs.
    let mut env = Vec::new();
    for entry in rest.split(|&b| b == 0) {
        if entry.is_empty() {
            if !env.is_empty() {
                break;
            }
            continue;
        }
        if entry.contains(&b'=') {
            if !env.is_empty() {
                env.push(0);
            }
            env.extend_from_slice(entry);
        }
    }
    // If NUL padding was skipped and the buffer left zero env entries while the
    // last parsed argument looks like an env assignment (`KEY=VAL`), an empty
    // `argv[0]` may have been consumed as padding and pulled env into `args`.
    // Reject the ambiguous layout so secrets can never leak into `args`.
    if padding > 0 && env.is_empty() && args.last().is_some_and(|a| looks_like_env(a)) {
        return None;
    }
    Some((args, env))
}

fn looks_like_env(s: &str) -> bool {
    let Some((key, _)) = s.split_once('=') else { return false };
    !key.is_empty()
        && !key.starts_with('-')
        && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Classify a macOS `XPC_SERVICE_NAME` value into a system slice.
///
/// LaunchAgents (such as `homebrew.mxcl.postgresql@16` or custom user daemons)
/// receive their launchd label here. Processes started interactively inside a
/// terminal or GUI app receive `"0"`, `"application.<bundle-id>.<id>"`, or a
/// known interactive app label — none of those are background services.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_xpc_service(name: &str) -> Slice {
    const INTERACTIVE_BUNDLES: &[&str] = &[
        "com.apple.terminal",
        "com.googlecode.iterm2",
        "com.mitchellh.ghostty",
        "net.kovidgoyal.kitty",
        "org.alacritty",
        "io.alacritty",
        "com.github.wez.wezterm",
        "dev.warp.warp-",
        "co.zeit.hyper",
        "org.tabby",
        "com.microsoft.vscode",
        "com.todesktop.230313mzl4w4u92", // Cursor
        "com.exafunction.windsurf",
        "dev.zed.zed",
        "com.apple.dt.xcode",
        "com.sublimetext.",
        "com.jetbrains.",
    ];
    let name = name.trim();
    if name.is_empty() || name == "0" {
        return Slice::Other;
    }
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("application.")
        || lower.starts_with("com.apple.xpc.launchd.oneshot.")
        || INTERACTIVE_BUNDLES.iter().any(|prefix| lower.starts_with(prefix))
    {
        return Slice::Other;
    }
    Slice::Service
}

/// Extract `XPC_SERVICE_NAME` from NUL-separated environment bytes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn xpc_service_from_environ(raw: &[u8]) -> Option<String> {
    for entry in raw.split(|&b| b == 0) {
        if let Some(val) = entry.strip_prefix(b"XPC_SERVICE_NAME=") {
            return Some(String::from_utf8_lossy(val).into_owned());
        }
    }
    None
}

/// Extract `PWD` from NUL-separated environment bytes.
#[cfg(target_os = "macos")]
fn pwd_from_environ(raw: &[u8]) -> Option<PathBuf> {
    for entry in raw.split(|&b| b == 0) {
        if let Some(val) = entry.strip_prefix(b"PWD=") {
            if !val.is_empty() {
                let path = PathBuf::from(OsStr::from_bytes(val));
                if path.is_absolute() {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Derive `(Hints, Slice)` from a macOS process's raw environ (or `None` if
/// reading environ failed, e.g. `EPERM` on a hardened/SIP system binary).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_macos_origin(raw: Option<&[u8]>) -> (Hints, Slice) {
    let Some(raw) = raw else {
        // Fail closed on unreadable environment: treat as managed service unless
        // the process has a controlling tty (handled by caller's `by_hand`).
        return (Hints::default(), Slice::Service);
    };
    let hints = super::parse_environ(raw);
    let slice = match xpc_service_from_environ(raw) {
        Some(name) => parse_xpc_service(&name),
        None => Slice::Other,
    };
    (hints, slice)
}

// ------------------------------------------------------------ macOS syscalls

#[cfg(target_os = "macos")]
mod sys {
    use super::*;

    const PROC_UID_ONLY: u32 = 4;
    const PROC_FLAG_SYSTEM: u32 = 1;
    const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
    const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
    const SOCKINFO_TCP: i32 = 2;
    const TSI_S_LISTEN: i32 = 1;
    const NODEV: u32 = u32::MAX;
    // Matches `HOST_VM_INFO64_REV1_COUNT` in XNU `<mach/vm_statistics.h>`,
    // valid on macOS 10.9 through macOS 26 (unlike libc 0.2.192's expanded 104).
    const HOST_VM_INFO64_REV1_COUNT: libc::mach_msg_type_number_t = 38;

    #[allow(dead_code)]
    #[repr(C)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: libc::off_t,
        fi_type: i32,
        fi_guardflags: u32,
    }

    #[allow(dead_code)]
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        pfi: ProcFileInfo,
        pvip: libc::vnode_info_path,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct SockBufInfo {
        sbi_cc: u32,
        sbi_hiwat: u32,
        sbi_mbcnt: u32,
        sbi_mbmax: u32,
        sbi_lowat: u32,
        sbi_flags: i16,
        sbi_timeo: i16,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct InV4 {
        in4_tos: u8,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct InV6 {
        in6_hlim: u8,
        in6_cksum: i32,
        in6_ifindex: u16,
        in6_hops: i16,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct InSockInfo {
        insi_fport: i32,
        insi_lport: i32,
        insi_gencnt: u64,
        insi_flags: u32,
        insi_flow: u32,
        insi_vflag: u8,
        insi_ip_ttl: u8,
        rfu_1: u32,
        insi_faddr: [u8; 16],
        insi_laddr: [u8; 16],
        insi_v4: InV4,
        insi_v6: InV6,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct TcpSockInfo {
        tcpsi_ini: InSockInfo,
        tcpsi_state: i32,
        tcpsi_timer: [i32; 4],
        tcpsi_mss: i32,
        tcpsi_flags: u32,
        rfu_1: u32,
        tcpsi_tp: u64,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Copy, Clone)]
    union SocketProto {
        pri_tcp: TcpSockInfo,
        // `struct un_sockinfo` is the largest union member in XNU `proc_info.h`
        // (16 bytes + 2 * 255 bytes padded to 8-byte alignment = 528 bytes).
        _max_size: [u8; 528],
    }

    #[allow(dead_code)]
    #[repr(C)]
    struct SocketInfo {
        soi_stat: libc::vinfo_stat,
        soi_so: u64,
        soi_pcb: u64,
        soi_type: i32,
        soi_protocol: i32,
        soi_family: i32,
        soi_options: i16,
        soi_linger: i16,
        soi_state: i16,
        soi_qlen: i16,
        soi_incqlen: i16,
        soi_qlimit: i16,
        soi_timeo: i16,
        soi_error: u16,
        soi_oobmark: u32,
        soi_rcv: SockBufInfo,
        soi_snd: SockBufInfo,
        soi_kind: i32,
        rfu_1: u32,
        soi_proto: SocketProto,
    }

    #[allow(dead_code)]
    #[repr(C)]
    struct SocketFdInfo {
        pfi: ProcFileInfo,
        psi: SocketInfo,
    }

    // Verified against Apple XNU `bsd/sys/proc_info.h` on both arm64 & x86_64.
    const _: () = {
        assert!(size_of::<ProcFileInfo>() == 24);
        assert!(size_of::<VnodeFdInfoWithPath>() == 1200);
        assert!(offset_of!(VnodeFdInfoWithPath, pvip) == 24);
        assert!(size_of::<InSockInfo>() == 80);
        assert!(size_of::<TcpSockInfo>() == 120);
        assert!(offset_of!(TcpSockInfo, tcpsi_state) == 80);
        assert!(size_of::<SocketInfo>() == 768);
        assert!(offset_of!(SocketInfo, soi_kind) == 232);
        assert!(offset_of!(SocketInfo, soi_proto) == 240);
        assert!(size_of::<SocketFdInfo>() == 792);
        assert!(offset_of!(SocketFdInfo, psi) == 24);
    };

    /// Mach absolute time conversion ratio `(numer, denom)` to nanoseconds.
    #[allow(deprecated)]
    fn timebase() -> (u64, u64) {
        static TB: OnceLock<(u64, u64)> = OnceLock::new();
        *TB.get_or_init(|| {
            let mut info = libc::mach_timebase_info { numer: 1, denom: 1 };
            // SAFETY: `info` is valid for writing.
            let ret = unsafe { libc::mach_timebase_info(&mut info) };
            if ret == 0 && info.denom > 0 {
                (u64::from(info.numer), u64::from(info.denom))
            } else {
                (1, 1)
            }
        })
    }

    fn mach_to_ns(raw: u64) -> u64 {
        let (numer, denom) = timebase();
        ((u128::from(raw) * u128::from(numer)) / u128::from(denom)) as u64
    }

    /// Cached host Mach port so repeated calls do not leak send rights.
    fn host_port() -> libc::mach_port_t {
        static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
        // SAFETY: returns the process's host port.
        #[allow(deprecated)]
        *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
    }

    fn argmax() -> usize {
        static MAX: OnceLock<usize> = OnceLock::new();
        *MAX.get_or_init(|| {
            let mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
            let mut val: libc::c_int = 0;
            let mut size = size_of::<libc::c_int>();
            // SAFETY: `mib` has 2 elements and `val` holds `size` bytes.
            let ok = unsafe {
                libc::sysctl(
                    mib.as_ptr().cast_mut(),
                    2,
                    (&mut val as *mut libc::c_int).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if ok == 0 && val > 0 {
                (val as usize).clamp(4096, 1 << 20)
            } else {
                262_144
            }
        })
    }

    fn dev_null_rdev() -> Option<u32> {
        static RDEV: OnceLock<Option<u32>> = OnceLock::new();
        *RDEV.get_or_init(|| fs::metadata("/dev/null").ok().map(|m| m.rdev() as u32))
    }

    fn cstr_from_slice(bytes: &[libc::c_char]) -> String {
        let raw: &[u8] =
            // SAFETY: `c_char` and `u8` have identical size and alignment.
            unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<u8>(), bytes.len()) };
        let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        String::from_utf8_lossy(&raw[..len]).into_owned()
    }

    fn path_from_vip(vip_path: &[[libc::c_char; 32]; 32]) -> Option<PathBuf> {
        let raw: &[u8] =
            // SAFETY: `vip_path` is 1024 contiguous bytes of `c_char`.
            unsafe { std::slice::from_raw_parts(vip_path.as_ptr().cast::<u8>(), 1024) };
        let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(OsStr::from_bytes(&raw[..len])))
    }

    fn sid_of(pid: u32) -> u32 {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return 0 };
        // SAFETY: plain integer syscall. Returns -1 on EPERM/ESRCH.
        let sid = unsafe { libc::getsid(pid) };
        if sid > 0 { sid as u32 } else { 0 }
    }

    fn rusage_of(pid: u32) -> Option<libc::rusage_info_v4> {
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: all fields of `rusage_info_v4` are plain integers/arrays.
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: `proc_pid_rusage` takes `*mut rusage_info_t`, where libc
        // aliases `rusage_info_t` to `*mut c_void`; cast the struct address.
        let ret = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V4,
                (&mut info as *mut libc::rusage_info_v4).cast::<libc::rusage_info_t>(),
            )
        };
        (ret == 0).then_some(info)
    }

    fn bsd_start_us(sec: u64, usec: u64) -> u64 {
        sec.saturating_mul(1_000_000).saturating_add(usec)
    }

    /// Fetch `Stat` for `pid`. Tries `PROC_PIDTASKALLINFO` (fast, full info for
    /// our own processes) and falls back to `PROC_PIDT_SHORTBSDINFO` (which
    /// succeeds for PID 1 `launchd` and other users' ancestors like `sshd`).
    pub fn stat(pid: u32) -> Option<Stat> {
        let cpid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: all fields are numeric/byte arrays.
        let mut all: libc::proc_taskallinfo = unsafe { std::mem::zeroed() };
        let wanted = size_of::<libc::proc_taskallinfo>() as libc::c_int;
        // SAFETY: buffer holds `wanted` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                cpid,
                libc::PROC_PIDTASKALLINFO,
                0,
                (&mut all as *mut libc::proc_taskallinfo).cast(),
                wanted,
            )
        };
        if got == wanted {
            let b = &all.pbsd;
            let comm = {
                let name = cstr_from_slice(&b.pbi_name);
                if name.is_empty() { cstr_from_slice(&b.pbi_comm) } else { name }
            };
            let start = bsd_start_us(b.pbi_start_tvsec, b.pbi_start_tvusec);
            let ticks = mach_to_ns(all.ptinfo.pti_total_user.saturating_add(all.ptinfo.pti_total_system));
            return Some(Stat {
                id: ProcId { pid: b.pbi_pid, start },
                ppid: b.pbi_ppid,
                sid: sid_of(b.pbi_pid),
                on_tty: b.e_tdev != NODEV && b.e_tdev != 0,
                comm,
                ticks,
                args_at: 0,
                started: Some(b.pbi_start_tvsec as Epoch),
                footprint: None,
                ended: b.pbi_status == libc::SZOMB,
                paused: b.pbi_status == libc::SSTOP,
                kernel: b.pbi_pid == 0 || (b.pbi_flags & PROC_FLAG_SYSTEM) != 0,
            });
        }

        // Fallback for another user's process (PID 1 `launchd`, root `sshd`/`login`).
        // SAFETY: all fields are numeric/byte arrays.
        let mut short: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let short_size = size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
        // SAFETY: buffer holds `short_size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                cpid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&mut short as *mut libc::proc_bsdshortinfo).cast(),
                short_size,
            )
        };
        if got != short_size {
            return None;
        }
        Some(Stat {
            id: ProcId { pid: short.pbsi_pid, start: 0 },
            ppid: short.pbsi_ppid,
            sid: sid_of(short.pbsi_pid),
            on_tty: false,
            comm: cstr_from_slice(&short.pbsi_comm),
            ticks: 0,
            args_at: 0,
            started: None,
            footprint: None,
            ended: short.pbsi_status == libc::SZOMB,
            paused: short.pbsi_status == libc::SSTOP,
            kernel: short.pbsi_pid == 0 || (short.pbsi_flags & PROC_FLAG_SYSTEM) != 0,
        })
    }

    /// Verify pid, start time, and effective ownership in a single kernel query.
    /// Distinguishes confirmed exit (`Gone`) from unreadable live processes (`Unknown`).
    pub fn identity(id: ProcId) -> Identity {
        let Ok(cpid) = libc::c_int::try_from(id.pid) else { return Identity::Gone };
        let me = super::super::my_uid();
        // SAFETY: all fields are numeric/byte arrays.
        let mut all: libc::proc_taskallinfo = unsafe { std::mem::zeroed() };
        let wanted = size_of::<libc::proc_taskallinfo>() as libc::c_int;
        // SAFETY: buffer holds `wanted` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                cpid,
                libc::PROC_PIDTASKALLINFO,
                0,
                (&mut all as *mut libc::proc_taskallinfo).cast(),
                wanted,
            )
        };
        if got == wanted {
            let b = &all.pbsd;
            let start = bsd_start_us(b.pbi_start_tvsec, b.pbi_start_tvusec);
            if b.pbi_status == libc::SZOMB || start != id.start {
                return Identity::Gone;
            }
            return if b.pbi_uid == me { Identity::Mine } else { Identity::OtherUser };
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return Identity::Gone;
        }
        // Fallback: check whether it belongs to another user or exited, never
        // inventing `start: 0` as proof of exit.
        // SAFETY: all fields are numeric/byte arrays.
        let mut short: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let short_size = size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
        // SAFETY: buffer holds `short_size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                cpid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&mut short as *mut libc::proc_bsdshortinfo).cast(),
                short_size,
            )
        };
        if got == short_size {
            if short.pbsi_status == libc::SZOMB {
                return Identity::Gone;
            }
            return if short.pbsi_uid == me { Identity::Unknown } else { Identity::OtherUser };
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            Identity::Gone
        } else {
            Identity::Unknown
        }
    }

    /// All live processes of this user, sorted and deduplicated by pid.
    /// Returns `None` if enumeration failed or was incomplete (caller must fail closed).
    pub fn read_table() -> Option<Vec<Stat>> {
        let me = super::super::my_uid();
        // Apple's `proc_listpids()` returns 0 on failure (not -1), and byte count on success.
        let mut cap = {
            // SAFETY: null buffer queries current size in bytes.
            let bytes = unsafe { libc::proc_listpids(PROC_UID_ONLY, me, std::ptr::null_mut(), 0) };
            if bytes <= 0 {
                return None;
            }
            (bytes as usize / size_of::<libc::pid_t>()).max(64) + 64
        };
        let pids = loop {
            let mut buf: Vec<libc::pid_t> = vec![0; cap];
            let byte_cap = (buf.len() * size_of::<libc::pid_t>()) as libc::c_int;
            // SAFETY: `buf` has `byte_cap` writable bytes.
            let bytes = unsafe { libc::proc_listpids(PROC_UID_ONLY, me, buf.as_mut_ptr().cast(), byte_cap) };
            if bytes <= 0 {
                return None;
            }
            let count = bytes as usize / size_of::<libc::pid_t>();
            if count < buf.len() {
                buf.truncate(count);
                break buf;
            }
            if cap >= 131_072 {
                // Buffer still saturated at ceiling: incomplete scan, fail closed.
                return None;
            }
            cap *= 2;
        };

        let mut table: Vec<Stat> = pids
            .into_iter()
            .filter(|&p| p > 0)
            .filter_map(|p| {
                let pid = p as u32;
                let cpid = libc::c_int::try_from(pid).ok()?;
                // SAFETY: all fields are numeric/byte arrays.
                let mut all: libc::proc_taskallinfo = unsafe { std::mem::zeroed() };
                let wanted = size_of::<libc::proc_taskallinfo>() as libc::c_int;
                // SAFETY: buffer holds `wanted` bytes.
                let got = unsafe {
                    libc::proc_pidinfo(
                        cpid,
                        libc::PROC_PIDTASKALLINFO,
                        0,
                        (&mut all as *mut libc::proc_taskallinfo).cast(),
                        wanted,
                    )
                };
                if got == wanted {
                    let b = &all.pbsd;
                    let ended = b.pbi_status == libc::SZOMB;
                    let kernel = b.pbi_pid == 0 || (b.pbi_flags & PROC_FLAG_SYSTEM) != 0;
                    if b.pbi_uid != me || kernel || ended {
                        return None;
                    }
                    let comm = {
                        let name = cstr_from_slice(&b.pbi_name);
                        if name.is_empty() { cstr_from_slice(&b.pbi_comm) } else { name }
                    };
                    return Some(Stat {
                        id: ProcId { pid: b.pbi_pid, start: bsd_start_us(b.pbi_start_tvsec, b.pbi_start_tvusec) },
                        ppid: b.pbi_ppid,
                        sid: sid_of(b.pbi_pid),
                        on_tty: b.e_tdev != NODEV && b.e_tdev != 0,
                        comm,
                        ticks: mach_to_ns(all.ptinfo.pti_total_user.saturating_add(all.ptinfo.pti_total_system)),
                        args_at: 0,
                        started: Some(b.pbi_start_tvsec as Epoch),
                        footprint: None,
                        ended,
                        paused: b.pbi_status == libc::SSTOP,
                        kernel,
                    });
                }
                // If an own-UID process is still alive (not ESRCH) but task info was
                // restricted, retain its short BSD entry so it stays visible to safety checks.
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    return None;
                }
                let mut short: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
                let short_size = size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
                let got = unsafe {
                    libc::proc_pidinfo(
                        cpid,
                        libc::PROC_PIDT_SHORTBSDINFO,
                        0,
                        (&mut short as *mut libc::proc_bsdshortinfo).cast(),
                        short_size,
                    )
                };
                if got != short_size {
                    return None;
                }
                let ended = short.pbsi_status == libc::SZOMB;
                let kernel = short.pbsi_pid == 0 || (short.pbsi_flags & PROC_FLAG_SYSTEM) != 0;
                if short.pbsi_uid != me || kernel || ended {
                    return None;
                }
                Some(Stat {
                    id: ProcId { pid: short.pbsi_pid, start: 0 },
                    ppid: short.pbsi_ppid,
                    sid: sid_of(short.pbsi_pid),
                    on_tty: false,
                    comm: cstr_from_slice(&short.pbsi_comm),
                    ticks: 0,
                    args_at: 0,
                    started: None,
                    footprint: None,
                    ended,
                    paused: short.pbsi_status == libc::SSTOP,
                    kernel,
                })
            })
            .collect();
        table.sort_unstable_by_key(|s| s.id.pid);
        table.dedup_by_key(|s| s.id.pid);
        // Sanity check: our own process must be present; otherwise the scan was incomplete.
        let self_pid = std::process::id();
        table.binary_search_by_key(&self_pid, |s| s.id.pid).ok()?;
        Some(table)
    }

    fn read_procargs2(pid: u32) -> Option<(Vec<String>, Vec<u8>)> {
        let cpid = libc::c_int::try_from(pid).ok()?;
        let mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, cpid];
        let limit = argmax();
        let mut cap = 16_384.min(limit);
        loop {
            let mut size = cap;
            let mut buf = vec![0u8; size];
            // SAFETY: `mib` has 3 elements; `buf` holds `size` writable bytes.
            let ok = unsafe {
                libc::sysctl(
                    mib.as_ptr().cast_mut(),
                    3,
                    buf.as_mut_ptr().cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if ok == 0 {
                if size < 4 {
                    return None;
                }
                // `KERN_PROCARGS2` can succeed with truncated data if buffer was full;
                // retry at `argmax()` if we hit the initial cap.
                if size >= cap && cap < limit {
                    cap = limit;
                    continue;
                }
                buf.truncate(size);
                return parse_procargs2(&buf);
            }
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOMEM) && cap < limit {
                cap = limit;
                continue;
            }
            return None;
        }
    }

    pub fn args_of(pid: u32) -> Vec<String> {
        read_procargs2(pid).map(|(args, _)| args).unwrap_or_default()
    }

    pub fn origin_of(pid: u32) -> (Hints, Slice) {
        let env = read_procargs2(pid).map(|(_, env)| env);
        parse_macos_origin(env.as_deref())
    }

    pub fn slice_of(pid: u32) -> Slice {
        origin_of(pid).1
    }

    pub fn exe_of(pid: u32) -> String {
        let Ok(cpid) = libc::c_int::try_from(pid) else { return String::new() };
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` holds `buf.len()` writable bytes.
        let len = unsafe { libc::proc_pidpath(cpid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if len <= 0 {
            return String::new();
        }
        buf.truncate(len as usize);
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// Current working directory and whether it has been deleted.
    ///
    /// Unlike Linux, macOS does not append `" (deleted)"` to unlinked paths;
    /// `PROC_PIDVNODEPATHINFO` either returns the cached path (even after
    /// `rm -rf`) or an empty path with `vst_nlink == 0`.
    pub fn cwd_of(pid: u32) -> (Option<PathBuf>, bool) {
        let Ok(cpid) = libc::c_int::try_from(pid) else { return (None, false) };
        // SAFETY: all fields are numeric/byte arrays.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let wanted = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        // SAFETY: buffer holds `wanted` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                cpid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast(),
                wanted,
            )
        };
        if got != wanted {
            return (None, false);
        }
        let stat = &info.pvi_cdir.vip_vi.vi_stat;
        if let Some(path) = path_from_vip(&info.pvi_cdir.vip_path) {
            if !path.is_absolute() {
                return (None, false);
            }
            // Only mark as deleted on confirmed absence (never on EACCES/EPERM/EIO).
            // If deleted and recreated at the same path, it is not gone (same rule as Linux).
            let gone = match fs::symlink_metadata(&path) {
                Ok(m) => !m.is_dir(),
                Err(e) => matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory),
            };
            return (Some(path), gone);
        }
        // Empty path with a deleted vnode (`vst_nlink == 0` and valid inode):
        // the directory was unlinked and evicted from XNU's namecache.
        if stat.vst_ino != 0 && stat.vst_nlink == 0 {
            // Best-effort canonical path hint from `PWD` only when confirmed absent.
            let hint = read_procargs2(pid)
                .and_then(|(_, env)| pwd_from_environ(&env))
                .map(|p| crate::scan::canonical(&p))
                .filter(|p| {
                    matches!(
                        fs::symlink_metadata(p),
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
                    )
                });
            return (hint, true);
        }
        (None, false)
    }

    pub fn memory_of(pid: u32, _is_fork: bool, _private_cache: &mut Option<(u64, u64)>) -> (u64, u64) {
        if let Some(r) = rusage_of(pid) {
            return (r.ri_phys_footprint, 0);
        }
        (0, 0)
    }

    pub fn system_memory() -> (u64, u64) {
        let mib = [libc::CTL_HW, libc::HW_MEMSIZE];
        let mut total: u64 = 0;
        let mut size = size_of::<u64>();
        // SAFETY: `mib` has 2 elements; `total` holds `size` bytes.
        let ok = unsafe {
            libc::sysctl(
                mib.as_ptr().cast_mut(),
                2,
                (&mut total as *mut u64).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if ok != 0 || total == 0 {
            return (0, 0);
        }

        // SAFETY: all fields of `vm_statistics64` are integers.
        let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count = HOST_VM_INFO64_REV1_COUNT;
        // SAFETY: `vm` is larger than `HOST_VM_INFO64_REV1_COUNT` integer words.
        let kr = unsafe {
            libc::host_statistics64(
                host_port(),
                libc::HOST_VM_INFO64,
                (&mut vm as *mut libc::vm_statistics64).cast(),
                &mut count,
            )
        };
        if kr != 0 {
            return (total, 0);
        }
        // SAFETY: plain query.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = if page > 0 { page as u64 } else { 4096 };
        // Matches Activity Monitor's "Memory Used": app (internal - purgeable) + wired + compressed.
        let app = u64::from(vm.internal_page_count).saturating_sub(u64::from(vm.purgeable_count));
        let used = app
            .saturating_add(u64::from(vm.wire_count))
            .saturating_add(u64::from(vm.compressor_page_count))
            .saturating_mul(page);
        (total, used.min(total))
    }

    /// Last modification time of fd 1 if it is a regular file or non-null terminal.
    pub fn last_output(pid: u32) -> Epoch {
        let Ok(cpid) = libc::c_int::try_from(pid) else { return 0 };
        // SAFETY: all fields are numeric/byte arrays.
        let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
        let wanted = size_of::<VnodeFdInfoWithPath>() as libc::c_int;
        // SAFETY: buffer holds `wanted` bytes.
        let got = unsafe {
            libc::proc_pidfdinfo(
                cpid,
                1,
                PROC_PIDFDVNODEPATHINFO,
                (&mut info as *mut VnodeFdInfoWithPath).cast(),
                wanted,
            )
        };
        if got != wanted {
            return 0;
        }
        let st = &info.pvip.vip_vi.vi_stat;
        let kind = st.vst_mode & libc::S_IFMT;
        if kind == libc::S_IFREG {
            return st.vst_mtime;
        }
        if kind == libc::S_IFCHR {
            let is_null = dev_null_rdev().is_some_and(|r| st.vst_rdev == r)
                || path_from_vip(&info.pvip.vip_path)
                    .is_some_and(|p| p == Path::new("/dev/null") || p == Path::new("/dev/zero"));
            if !is_null {
                return st.vst_mtime;
            }
        }
        0
    }

    /// Listening TCP ports owned by `pid`.
    pub fn listening_ports_of(pid: u32) -> Vec<u16> {
        let Ok(cpid) = libc::c_int::try_from(pid) else { return Vec::new() };
        // Query fd list size in bytes, then read with headroom.
        // SAFETY: null buffer queries required bytes.
        let needed = unsafe { libc::proc_pidinfo(cpid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if needed <= 0 {
            return Vec::new();
        }
        let mut cap = (needed as usize / size_of::<libc::proc_fdinfo>()) + 16;
        let fds = loop {
            let mut buf: Vec<libc::proc_fdinfo> =
                // SAFETY: `proc_fdinfo` is `{ i32, u32 }`.
                vec![unsafe { std::mem::zeroed() }; cap];
            let byte_cap = (buf.len() * size_of::<libc::proc_fdinfo>()) as libc::c_int;
            // SAFETY: `buf` holds `byte_cap` writable bytes.
            let got = unsafe { libc::proc_pidinfo(cpid, libc::PROC_PIDLISTFDS, 0, buf.as_mut_ptr().cast(), byte_cap) };
            if got <= 0 {
                return Vec::new();
            }
            let count = got as usize / size_of::<libc::proc_fdinfo>();
            if count < buf.len() || cap >= 65_536 {
                buf.truncate(count);
                break buf;
            }
            cap *= 2;
        };

        let mut ports = Vec::new();
        let sock_size = size_of::<SocketFdInfo>() as libc::c_int;
        for fd in fds {
            if fd.proc_fdtype as libc::c_int != libc::PROX_FDTYPE_SOCKET {
                continue;
            }
            // SAFETY: all fields are numeric/byte arrays.
            let mut info: SocketFdInfo = unsafe { std::mem::zeroed() };
            // SAFETY: buffer holds `sock_size` bytes.
            let got = unsafe {
                libc::proc_pidfdinfo(
                    cpid,
                    fd.proc_fd,
                    PROC_PIDFDSOCKETINFO,
                    (&mut info as *mut SocketFdInfo).cast(),
                    sock_size,
                )
            };
            if got != sock_size {
                continue;
            }
            let psi = &info.psi;
            let is_inet = psi.soi_family == libc::AF_INET || psi.soi_family == libc::AF_INET6;
            let is_tcp = psi.soi_type == libc::SOCK_STREAM
                && (psi.soi_protocol == 0 || psi.soi_protocol == libc::IPPROTO_TCP)
                && psi.soi_kind == SOCKINFO_TCP;
            if !is_inet || !is_tcp {
                continue;
            }
            // SAFETY: `soi_kind == SOCKINFO_TCP` guarantees `pri_tcp` is the active union variant.
            let tcp = unsafe { &psi.soi_proto.pri_tcp };
            if tcp.tcpsi_state == TSI_S_LISTEN {
                // `insi_lport` stores a network-byte-order u16 in the low 16 bits of an `i32`.
                let port = u16::from_be(tcp.tcpsi_ini.insi_lport as u16);
                if port != 0 {
                    ports.push(port);
                }
            }
        }
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    #[derive(Default)]
    pub struct PortIndex;

    #[derive(Default)]
    pub struct ProcPorts {
        ports: Option<Vec<u16>>,
    }

    impl ProcPorts {
        pub fn is_empty_and_checked(&self) -> bool {
            self.ports.as_ref().is_some_and(Vec::is_empty)
        }
    }

    impl PortIndex {
        pub fn begin(&mut self, _all: &[&ProcPorts]) -> Vec<u64> {
            Vec::new()
        }

        pub fn update(&self, pid: u32, cache: &mut ProcPorts, _missing: &mut Vec<u64>) {
            // Re-scan candidate processes each sample so delayed binds, closed
            // sockets and inherited listeners are always current.
            cache.ports = Some(listening_ports_of(pid));
        }

        pub fn finish(&mut self, _all: &[&ProcPorts]) {}

        pub fn ports(&self, cache: &ProcPorts) -> Vec<u16> {
            cache.ports.clone().unwrap_or_default()
        }
    }

    pub fn tick_rate() -> u64 {
        1_000_000_000
    }

    pub fn uptime() -> f64 {
        0.0
    }

    pub fn started(stat: &Stat, now: Epoch, _uptime: f64, _tick_rate: f64) -> Epoch {
        stat.started.unwrap_or(now)
    }

    pub fn is_same_image(before: &Stat, now: &Stat) -> bool {
        before.comm == now.comm
    }

    #[cfg(test)]
    mod macos_tests {
        use super::*;
        use std::net::TcpListener;

        #[test]
        fn detects_real_ipv4_and_ipv6_listening_ports() {
            let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
            let p4 = v4.local_addr().unwrap().port();
            let v6 = TcpListener::bind("[::1]:0").ok();
            let p6 = v6.as_ref().map(|l| l.local_addr().unwrap().port());

            let ports = listening_ports_of(std::process::id());
            assert!(ports.contains(&p4), "missing IPv4 port {p4} in {ports:?}");
            if let Some(p6) = p6 {
                assert!(ports.contains(&p6), "missing IPv6 port {p6} in {ports:?}");
            }
            drop(v4);
            drop(v6);
        }

        #[test]
        fn reads_launchd_pid_1_without_root() {
            let launchd = stat(1).expect("should read PID 1 via PROC_PIDT_SHORTBSDINFO");
            assert_eq!(launchd.id.pid, 1);
            assert!(!launchd.ended);
        }

        #[test]
        fn system_memory_is_sane() {
            let (total, used) = system_memory();
            assert!(total > 0 && used > 0 && used <= total, "total={total} used={used}");
        }

        #[test]
        fn reads_own_procargs2_and_identity() {
            let me = std::process::id();
            let (args, env) = read_procargs2(me).expect("should read own KERN_PROCARGS2");
            assert!(!args.is_empty());
            assert!(env.windows(5).any(|w| w == b"PATH="), "expected PATH in own environ");
            let s = stat(me).unwrap();
            assert_eq!(identity(s.id), Identity::Mine);
            assert_eq!(identity(ProcId { start: s.id.start + 1, ..s.id }), Identity::Gone);
        }
    }
}

#[cfg(target_os = "macos")]
pub use sys::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_procargs2(exec: &[u8], pad: usize, argv: &[&[u8]], env: &[&[u8]]) -> Vec<u8> {
        let mut buf = (argv.len() as i32).to_ne_bytes().to_vec();
        buf.extend_from_slice(exec);
        buf.push(0);
        buf.extend(std::iter::repeat_n(0u8, pad));
        for a in argv {
            buf.extend_from_slice(a);
            buf.push(0);
        }
        for e in env {
            buf.extend_from_slice(e);
            buf.push(0);
        }
        buf.push(0);
        buf
    }

    #[test]
    fn parses_procargs2_preserving_empty_args_and_hiding_env() {
        let raw = pack_procargs2(
            b"/opt/homebrew/bin/node",
            5,
            &[b"node", b"", b"server.js", b"--port", b"3000"],
            &[b"SECRET_KEY=hunter2", b"CLAUDE_PID=42", b"XPC_SERVICE_NAME=0"],
        );
        let (args, env) = parse_procargs2(&raw).unwrap();
        assert_eq!(args, ["node", "", "server.js", "--port", "3000"]);
        let (hints, slice) = parse_macos_origin(Some(&env));
        assert_eq!(hints, Hints { service: None, agent: Some(42), by_agent: true });
        assert_eq!(slice, Slice::Other);
    }

    #[test]
    fn procargs2_handles_truncation_and_malformed_input() {
        assert!(parse_procargs2(&[]).is_none());
        assert!(parse_procargs2(&(-1i32).to_ne_bytes()).is_none());
        let mut truncated = (3i32).to_ne_bytes().to_vec();
        truncated.extend_from_slice(b"/bin/sh\0\0\0sh\0-c\0unterminated");
        // Truncated buffers are rejected so unreadable env fails closed.
        assert!(parse_procargs2(&truncated).is_none());
        // Empty argv[0] after alignment padding must never pull env vars into args.
        let ambiguous = pack_procargs2(b"/bin/x", 2, &[b"", b"arg1"], &[b"MODE=test"]);
        assert!(parse_procargs2(&ambiguous).is_none());
    }

    #[test]
    fn xpc_service_distinguishes_daemons_from_apps() {
        for service in [
            "homebrew.mxcl.postgresql@16",
            "com.example.sync-daemon",
            "com.example.encoder",
            "homebrew.mxcl.code-server",
            "homebrew.mxcl.openssh",
            "homebrew.mxcl.colima",
        ] {
            assert_eq!(parse_xpc_service(service), Slice::Service, "{service}");
        }
        for interactive in [
            "",
            "0",
            "application.com.mitchellh.ghostty.12345.67890",
            "application.com.apple.Terminal.99",
            "com.apple.xpc.launchd.oneshot.0x10000001.Terminal",
            "com.googlecode.iterm2",
            "com.microsoft.VSCode",
            "dev.zed.Zed",
            "dev.warp.Warp-Stable",
        ] {
            assert_eq!(parse_xpc_service(interactive), Slice::Other, "{interactive}");
        }
        // Unreadable environ fails closed to Service.
        assert_eq!(parse_macos_origin(None).1, Slice::Service);
    }
}
