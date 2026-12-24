//! Stopping processes.

use crate::model::{ProcId, Stop};
use crate::scan::procs::{self, Identity};
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::{Duration, Instant};

/// How long the topmost process gets to end the others itself.
const HEAD_START: Duration = Duration::from_millis(250);
/// How long the kernel gets to clear away what was killed.
const LAST_WAIT: Duration = Duration::from_secs(2);

/// Ask every member to end (SIGTERM), wait up to `patience`, then insist
/// (SIGKILL). Checks pid and start time before every signal. Ok if none is left.
///
/// The topmost process is asked first and alone. Runners such as nodemon end
/// their children properly when asked, but start them again if those are taken
/// from under them; and a shell whose child is killed reports it in somebody's
/// terminal. Plain `sh -c` ends without telling its children, so the rest is
/// asked right after it is gone, or after a moment.
pub fn stop(what: &Stop, patience: Duration) -> Result<(), String> {
    let mut ids = vec![what.root];
    ids.extend(what.members.iter().filter(|m| **m != what.root));

    let own = procs::own_line();
    let mut targets = Vec::with_capacity(ids.len());
    for id in &ids {
        if id.pid <= 1 {
            return Err(format!("{} is not yours to stop", what.title));
        }
        match procs::identity(*id) {
            Identity::Gone => continue,
            Identity::OtherUser => return Err(format!("{} is not yours to stop", what.title)),
            Identity::Unknown => return Err(format!("{} could not be verified", what.title)),
            Identity::Mine => {
                if own.contains(&id.pid) {
                    return Err(format!("{} is running cure", what.title));
                }
                if let Some(target) = Target::open(*id).map_err(|_| format!("{} could not be verified", what.title))? {
                    targets.push(target);
                }
            }
        }
    }

    let mut group = Group { targets, ids, own };
    if group.targets.is_empty() {
        return Ok(());
    }
    let no = |_: io::Error| format!("{} did not stop", what.title);
    let started = Instant::now();

    group.add_new().map_err(|_| format!("{} did not stop", what.title))?;
    if group.targets[0].id == what.root {
        group.targets[0].ask().map_err(no)?;
        wait(&group.targets[..1], started + HEAD_START.min(patience));
    }
    group.add_new().map_err(|_| format!("{} did not stop", what.title))?;
    for target in group.targets.iter().filter(|t| t.id != what.root) {
        target.ask().map_err(no)?;
    }
    if group.wait(started + patience) {
        return Ok(());
    }

    // Again and again, as a parent may have started another child in between.
    let last = Instant::now() + LAST_WAIT;
    loop {
        group.add_new().map_err(|_| format!("{} did not stop", what.title))?;
        for target in &group.targets {
            target.signal(libc::SIGKILL).map_err(no)?;
        }
        if group.wait(last.min(Instant::now() + Duration::from_millis(200))) {
            return Ok(());
        }
        if Instant::now() >= last {
            return Err(format!("{} did not stop", what.title));
        }
    }
}

struct Group {
    /// Everything that was ever part of it, parents first.
    ids: Vec<ProcId>,
    /// Those that may still be alive.
    targets: Vec<Target>,
    /// Pids on our own ancestor chain; never signaled.
    own: Vec<u32>,
}

impl Group {
    /// Take in the children that were started since we looked last.
    fn add_new(&mut self) -> Result<(), ()> {
        let joined = procs::try_joined_since(&self.ids).ok_or(())?;
        for id in joined {
            if id.pid <= 1 || self.own.contains(&id.pid) {
                continue;
            }
            if procs::identity(id) != Identity::Mine {
                continue;
            }
            if let Some(target) = Target::open(id)? {
                self.targets.push(target);
                self.ids.push(id);
            }
        }
        Ok(())
    }

    /// True only if all of them are confirmed gone.
    fn wait(&mut self, until: Instant) -> bool {
        wait(&self.targets, until);
        self.targets.retain(|t| procs::identity(t.id) != Identity::Gone);
        self.targets.is_empty()
    }
}

/// Wait until all of them are confirmed gone, or until then.
fn wait(targets: &[Target], until: Instant) {
    loop {
        let alive = || targets.iter().filter(|t| procs::identity(t.id) != Identity::Gone);
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || alive().next().is_none() {
            return;
        }
        let mut handles: Vec<libc::pollfd> = alive()
            .filter_map(|t| t.handle.as_ref())
            .map(|h| libc::pollfd { fd: h.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        if handles.is_empty() {
            std::thread::sleep(left.min(Duration::from_millis(10)));
            continue;
        }
        // A handle wakes us the moment its process ends. Without one, look often.
        let pause = if handles.len() == alive().count() { 250 } else { 10 };
        let pause = left.as_millis().clamp(1, pause) as libc::c_int;
        // SAFETY: the pointer and the length describe `handles`, which is non-empty and outlives the call.
        unsafe { libc::poll(handles.as_mut_ptr(), handles.len() as libc::nfds_t, pause) };
    }
}

/// A process we may signal.
struct Target {
    id: ProcId,
    /// Stands for this very process, also after its pid went to another one.
    /// None on macOS, kernels before 5.3, and where a sandbox forbids it.
    handle: Option<OwnedFd>,
}

impl Target {
    /// Ok(None) if confirmed gone; Err(()) if identity cannot be verified.
    fn open(id: ProcId) -> Result<Option<Self>, ()> {
        #[cfg(target_os = "linux")]
        let handle = {
            // SAFETY: takes two numbers and returns a new file descriptor or -1.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, id.pid as libc::pid_t, 0) };
            // SAFETY: the descriptor is new, so nobody else owns it.
            (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
        };
        #[cfg(not(target_os = "linux"))]
        let handle = None;
        // Checked after opening: if the pid is still the right one now, then the
        // handle is too, and stays so.
        match procs::identity(id) {
            Identity::Mine => Ok(Some(Target { id, handle })),
            Identity::Gone => Ok(None),
            Identity::OtherUser | Identity::Unknown => Err(()),
        }
    }

    /// Ask it to end. One that was paused with Ctrl-Z must run again to hear it.
    fn ask(&self) -> io::Result<()> {
        let paused = procs::stat_of(self.id).is_some_and(|s| s.paused);
        self.signal(libc::SIGTERM)?;
        if paused {
            self.signal(libc::SIGCONT)?;
        }
        Ok(())
    }

    fn signal(&self, signal: libc::c_int) -> io::Result<()> {
        let ok = match &self.handle {
            #[cfg(target_os = "linux")]
            // SAFETY: no pointer but the null one, which means "nothing to add".
            Some(handle) => unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    handle.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                ) == 0
            },
            #[cfg(not(target_os = "linux"))]
            Some(_) => unreachable!(),
            None => {
                let Some(pid) = libc::pid_t::try_from(self.id.pid).ok().filter(|&p| p > 1) else {
                    return Err(io::Error::from_raw_os_error(libc::EPERM));
                };
                // Single kernel query verifies pid, start time, and effective UID together.
                match procs::identity(self.id) {
                    Identity::Gone => true,
                    Identity::OtherUser | Identity::Unknown => {
                        return Err(io::Error::from_raw_os_error(libc::EPERM));
                    }
                    // SAFETY: takes two numbers. The pid is above 1, so never a group.
                    Identity::Mine => unsafe { libc::kill(pid, signal) == 0 },
                }
            }
        };
        if ok {
            return Ok(());
        }
        match io::Error::last_os_error() {
            gone if gone.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            error => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::procs::live::{until, Stage};
    use crate::scan::procs::{is_alive, joined_since, Sampler};
    use std::path::Path;

    /// A stop for all of the processes of a unit, once there are this many.
    fn all_of(stage: &Stage, id: ProcId, count: usize) -> Stop {
        let unit = stage.unit(&mut Sampler::new(), id, |u| u.members.len() == count);
        Stop { root: unit.root, title: unit.title(), members: unit.members.iter().map(|m| m.id).collect() }
    }

    fn only(id: ProcId) -> Stop {
        Stop { root: id, title: "vite".into(), members: vec![id] }
    }

    fn wait_for(path: &Path) {
        until(|| path.exists().then_some(()));
    }

    #[test]
    fn one_that_ends_when_asked() {
        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "exec -a vite python3 @/wait.py");
        let start = Instant::now();
        assert_eq!(stop(&all_of(&stage, id, 1), Duration::from_secs(5)), Ok(()));
        assert!(!is_alive(id));
        assert!(start.elapsed() < Duration::from_secs(4), "waited longer than it took");
    }

    #[test]
    fn one_that_does_not_listen() {
        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "trap '' TERM; touch ready; exec -a vite python3 @/wait.py");
        wait_for(&stage.dir.join("ready"));
        let what = all_of(&stage, id, 1);
        let start = Instant::now();
        assert_eq!(stop(&what, Duration::from_millis(400)), Ok(()));
        assert!(!is_alive(id) && start.elapsed() >= Duration::from_millis(400));
    }

    #[test]
    fn a_tree() {
        let stage = Stage::new();
        let id = stage.detach(
            &stage.dir,
            "bash -c '(exec -a esbuild python3 @/wait.py --service=1) & exec -a vite python3 @/wait.py; true'; true",
        );
        let what = all_of(&stage, id, 3);
        assert_eq!(stop(&what, Duration::from_secs(5)), Ok(()));
        assert!(what.members.iter().all(|m| !is_alive(*m)));
    }

    /// The root is asked first, and gets to say so.
    #[test]
    fn a_runner_that_starts_its_child_again() {
        let stage = Stage::new();
        let line = "exec -a nodemon python3 -c \"import signal, subprocess, sys
def bye(*_): open('bye', 'w'); child.kill(); sys.exit()
signal.signal(signal.SIGTERM, bye)
while True:
    child = subprocess.Popen(['python3', '@/wait.py']); open('ready', 'w'); child.wait(); open('again', 'w')\"";
        let id = stage.detach(&stage.dir, line);
        wait_for(&stage.dir.join("ready"));
        let what = all_of(&stage, id, 2);
        assert_eq!(stop(&what, Duration::from_secs(5)), Ok(()));
        assert!(stage.dir.join("bye").exists() && !stage.dir.join("again").exists());
        assert!(what.members.iter().all(|m| !is_alive(*m)));
    }

    #[test]
    fn children_born_since_we_looked() {
        let stage = Stage::new();
        let line = "exec -a vite python3 -c \"import subprocess, os, time
while not os.path.exists('go'): time.sleep(.01)
subprocess.Popen(['python3', '@/wait.py']); time.sleep(100)\"";
        let id = stage.detach(&stage.dir, line);
        let what = all_of(&stage, id, 1);
        std::fs::write(stage.dir.join("go"), "").unwrap();
        let child = until(|| joined_since(&[id]).first().copied());
        assert_eq!(stop(&what, Duration::from_secs(5)), Ok(()));
        assert!(!is_alive(id) && !is_alive(child));
    }

    #[test]
    fn an_agent_goes_without_the_server_it_started() {
        let stage = Stage::new();
        let line = "exec -a claude python3 -c \"import subprocess, time
subprocess.Popen(['bash', '-c', 'exec -a vite python3 @/serve.py; true'], start_new_session=True); time.sleep(100)\"";
        let id = stage.detach(&stage.dir, line);
        stage.port(&stage.dir);
        let (units, _) = Sampler::new().sample();
        let vite = units.iter().find(|u| u.cwd.as_deref() == Some(&stage.dir) && u.label == "vite").unwrap().root;
        assert_eq!(stop(&all_of(&stage, id, 1), Duration::from_secs(5)), Ok(()));
        assert!(!is_alive(id) && is_alive(vite));
        assert_eq!(stop(&only(vite), Duration::from_secs(5)), Ok(()));
    }

    #[test]
    fn one_that_is_paused() {
        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "exec -a vite python3 @/wait.py");
        let what = all_of(&stage, id, 1);
        // SAFETY: a process this test started.
        unsafe { libc::kill(id.pid as i32, libc::SIGSTOP) };
        until(|| crate::scan::procs::stat_of(id)?.paused.then_some(()));
        let start = Instant::now();
        assert_eq!(stop(&what, Duration::from_secs(5)), Ok(()));
        assert!(start.elapsed() < Duration::from_secs(4), "it had to be killed");
    }

    #[test]
    fn one_that_has_ended_already() {
        let mut child = std::process::Command::new("sleep").arg("100").spawn().unwrap();
        let start = crate::scan::procs::start_of(child.id()).unwrap();
        let id = ProcId { pid: child.id(), start };
        assert!(is_alive(id));
        child.kill().unwrap();
        until(|| (!is_alive(id)).then_some(()));
        assert_eq!(stop(&only(id), Duration::from_secs(5)), Ok(())); // not collected yet
        child.wait().unwrap();
        assert_eq!(stop(&only(id), Duration::from_secs(5)), Ok(()));
    }

    #[test]
    fn a_pid_that_went_to_somebody_else() {
        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "exec -a vite python3 @/wait.py");
        assert_eq!(stop(&only(ProcId { start: id.start + 1, ..id }), Duration::from_millis(50)), Ok(()));
        std::thread::sleep(Duration::from_millis(50));
        assert!(is_alive(id));
    }

    #[test]
    fn without_handles() {
        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "exec -a vite python3 @/wait.py");
        let other = Target { id: ProcId { start: id.start + 1, ..id }, handle: None };
        other.signal(libc::SIGKILL).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(is_alive(id));
        let target = Target { id, handle: None };
        target.ask().unwrap();
        let start = Instant::now();
        wait(&[target], start + Duration::from_secs(5));
        assert!(!is_alive(id) && start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn what_is_not_ours_to_stop() {
        let say = |pid, start| stop(&only(ProcId { pid, start }), Duration::from_millis(50)).unwrap_err();
        assert_eq!(say(0, 0), "vite is not yours to stop");
        assert_eq!(say(1, 0), "vite is not yours to stop");
        for bad in [0, 1, u32::MAX] {
            let target = Target { id: ProcId { pid: bad, start: 0 }, handle: None };
            assert_eq!(target.signal(libc::SIGTERM).unwrap_err().raw_os_error(), Some(libc::EPERM));
        }
        let me = std::process::id();
        let start = |pid| crate::scan::procs::start_of(pid).unwrap();
        assert_eq!(say(me, start(me)), "vite is running cure");
        let parent = std::os::unix::process::parent_id();
        if parent > 1 {
            assert_eq!(say(parent, start(parent)), "vite is running cure");
        }
    }
}
