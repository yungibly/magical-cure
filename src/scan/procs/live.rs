//! Real processes for tests: started in a folder of their own, away from the
//! test itself, and ended with it.

use super::{table, ProcId, Sampler, Unit};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Listens on a port the system picks and writes it to the file `port`.
const SERVE: &str = "import socket, time
s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen()
open('port', 'w').write(str(s.getsockname()[1]))
time.sleep(100)
";

pub struct Stage {
    pub dir: PathBuf,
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
        Stage { dir }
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
        let out = Command::new("setsid")
            .args(["bash", "-c", "(exec bash -c \"$0\") >/dev/null 2>&1 </dev/null & echo $!", &line])
            .current_dir(cwd)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .output()
            .unwrap();
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        table::Proc::default().stat(pid).map(|s| ProcId { pid, start: s.start }).unwrap()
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

/// Everything that came from the stage ends with it. It is found by its folder:
/// what was started in the background has lost its parents by now.
impl Drop for Stage {
    fn drop(&mut self) {
        // More than once, as one may have started another before it was killed.
        for _ in 0..1000 {
            let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten();
            let pids = pids.filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
            let here: Vec<u32> =
                pids.filter(|p| table::cwd_of(*p).0.is_some_and(|c| c.starts_with(&self.dir))).collect();
            if here.is_empty() {
                break;
            }
            for pid in here {
                // SAFETY: a process this test started, in a folder of its own.
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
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
