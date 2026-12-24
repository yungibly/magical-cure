//! Real processes for tests: started in a folder of their own, away from the
//! test itself, and ended with it.

use super::{table, Identity, ProcId, Sampler, Unit};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Listens on a port the system picks and writes it to the file `port`.
const SERVE: &str = "import socket, time
s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen()
open('port', 'w').write(str(s.getsockname()[1]))
time.sleep(100)
";

/// On macOS, `/usr/bin/python3` is an `xcrun` shim and Homebrew's `bin/python3`
/// is a `pythonw` framework stub that `execv`s `Python.app/Contents/MacOS/Python`
/// and overwrites `argv[0]`. Resolve the actual running Mach-O binary via
/// `_NSGetExecutablePath` and its `PYTHONHOME` once, then expose it via a
/// private `.bin/python3` symlink on `PATH` so `exec -a` preserves `argv[0]`.
fn real_python() -> &'static Option<(PathBuf, Option<String>)> {
    static PY: OnceLock<Option<(PathBuf, Option<String>)>> = OnceLock::new();
    PY.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            const PROBE: &str = "import ctypes, os, sys
b = ctypes.create_string_buffer(4096)
n = ctypes.c_uint32(len(b))
f = ctypes.CDLL(None)._NSGetExecutablePath
f.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_uint32)]
f.restype = ctypes.c_int
p = os.fsdecode(b.value) if f(b, ctypes.byref(n)) == 0 else sys.executable
print(os.path.realpath(p))
print(sys.base_prefix)";
            let out = Command::new("python3").args(["-c", PROBE]).output().ok()?;
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut lines = text.lines();
                let exe = PathBuf::from(lines.next().filter(|s| !s.is_empty())?);
                let home = lines.next().filter(|s| !s.is_empty()).map(str::to_owned);
                return Some((exe, home));
            }
        }
        None
    })
}

pub struct Stage {
    pub dir: PathBuf,
    bin: Option<PathBuf>,
    spawned: Mutex<Vec<ProcId>>,
}

impl Stage {
    pub fn new() -> Stage {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("cure-live-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        // Looks like a checkout, so that unknown programs count.
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("serve.py"), SERVE).unwrap();
        std::fs::write(dir.join("wait.py"), "import time\ntime.sleep(100)\n").unwrap();
        let bin = real_python().as_ref().map(|(exe, _)| {
            let bin = dir.join(".bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(exe, bin.join("python3")).unwrap();
            bin
        });
        Stage { dir, bin, spawned: Mutex::new(Vec::new()) }
    }

    pub fn folder(&self, name: &str) -> PathBuf {
        let dir = self.dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Run a line of bash in the background of a shell that ends at once, the
    /// way agents do. Its environment does not tell who started it.
    pub fn detach(&self, cwd: &Path, line: &str) -> ProcId {
        let line = line.replace('@', &self.dir.to_string_lossy());
        let base_path = std::env::var("PATH").unwrap_or_default();
        let path = match &self.bin {
            Some(bin) => format!("{}:{base_path}", bin.display()),
            None => base_path,
        };
        let mut cmd = Command::new("bash");
        cmd.args(["-c", "(exec bash -c \"$0\") >/dev/null 2>&1 </dev/null & echo $!", &line])
            .current_dir(cwd)
            .env_clear()
            .env("PATH", path);
        if let Some((_, Some(home))) = real_python() {
            cmd.env("PYTHONHOME", home);
        }
        // SAFETY: `setsid` is async-signal-safe and called in the child before exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "detach failed: {}", String::from_utf8_lossy(&out.stderr));
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        if let Some(stat) = table::stat(pid) {
            self.spawned.lock().unwrap().push(stat.id);
            stat.id
        } else {
            // Fire-and-forget subshells (e.g. `(python3 serve.py &)`) can exit before stat().
            ProcId { pid, start: 0 }
        }
    }

    /// The unit with this process in it, once `ready` says yes.
    pub fn unit(&self, sampler: &mut Sampler, id: ProcId, ready: impl Fn(&Unit) -> bool) -> Unit {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let (units, _) = sampler.sample();
            let mut mine = units.into_iter().filter(|u| u.members.iter().any(|m| m.id == id));
            let found = mine.next();
            assert!(mine.next().is_none(), "one process in two units");
            match found {
                Some(unit) if ready(&unit) => return unit,
                other => assert!(Instant::now() < end, "never got there: {other:#?}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The port that serve.py in this folder listens on.
    pub fn port(&self, cwd: &Path) -> u16 {
        until(|| std::fs::read_to_string(cwd.join("port")).ok()?.parse().ok())
    }
}

/// Everything that came from the stage ends with it. Found both by its folder
/// and by validated tracked identities (since macOS may evict a deleted cwd path).
impl Drop for Stage {
    fn drop(&mut self) {
        let tracked: Vec<ProcId> = self.spawned.get_mut().unwrap().clone();
        // More than once, as one may have started another before it was killed.
        for _ in 0..1000 {
            let stats = table::read_table().unwrap_or_default();
            let mut here: Vec<ProcId> = stats
                .iter()
                .filter(|s| {
                    tracked.contains(&s.id)
                        || table::cwd_of(s.id.pid).0.is_some_and(|c| c.starts_with(&self.dir))
                })
                .map(|s| s.id)
                .collect();
            here.sort_unstable();
            here.dedup();
            if here.is_empty() {
                break;
            }
            for id in here {
                if table::identity(id) == Identity::Mine {
                    // SAFETY: validated same-process identity started in this test stage.
                    unsafe { libc::kill(id.pid as libc::pid_t, libc::SIGKILL) };
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn until<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < end, "never got there");
        std::thread::sleep(Duration::from_millis(10));
    }
}
