//! From a table of processes to units: what was started by one command, and is
//! ended by ending it.
//!
//! The tree is walked from the top. Terminals, shells, agents and editors are
//! where people (or agents) start things, so whatever is below one of them
//! begins something new: a *job*. A job is all of its processes down to the next
//! such place, and is named after the most telling one.

use super::names::{Class, Role};
use crate::model::Kind;
use std::path::Path;

pub struct Node<'a> {
    pub pid: u32,
    pub ppid: u32,
    pub start: u64,
    pub class: &'a Class,
    pub on_tty: bool,
    /// The lowest port it listens on.
    pub port: Option<u16>,
    pub cwd: Option<&'a Path>,
    /// It runs in somebody's project, see [`super::table::is_project`].
    pub in_project: bool,
    /// We know nothing about it but that it is a script or program of somebody's
    /// project, see [`super::table::is_homemade`].
    pub homemade: bool,
    pub tie: Tie,
}

/// How a process is related to cure itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tie {
    None,
    /// It started cure, or started what did.
    Above,
    Cure,
}

/// A unit in the making. Numbers are places in the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub root: usize,
    /// The process it is named after.
    pub lead: usize,
    pub kind: Kind,
    /// Root first, parents before their children.
    pub members: Vec<usize>,
    /// The agent (a draft) it was started from.
    pub agent: Option<usize>,
    /// The agent or editor (a draft) right above it.
    pub host: Option<usize>,
    /// We know nothing about it, so it is worth a mention only if it was left
    /// alone.
    pub unknown: bool,
}

/// What is above the process we are looking at.
#[derive(Clone, Copy, Default)]
struct Above {
    /// Takes in whatever is not a unit of its own.
    host: Option<usize>,
    agent: Option<usize>,
    /// There is a shell in between. Agents run commands in a shell; what they
    /// start without one is their own machinery.
    shell: bool,
}

pub fn fold(nodes: &[Node]) -> Vec<Draft> {
    let mut fold = Fold { nodes, first: vec![NONE; nodes.len()], next: vec![NONE; nodes.len()], drafts: Vec::new() };
    let mut roots = Vec::new();
    // Backwards, so that the lists of children end up in order.
    for i in (0..nodes.len()).rev() {
        match nodes.binary_search_by_key(&nodes[i].ppid, |n| n.pid) {
            Ok(parent) if parent != i => {
                fold.next[i] = fold.first[parent];
                fold.first[parent] = i;
            }
            _ => roots.push(i),
        }
    }
    for root in roots.into_iter().rev() {
        fold.place(root, Above::default());
    }
    fold.drafts
}

const NONE: usize = usize::MAX;

struct Fold<'a> {
    /// Sorted by pid.
    nodes: &'a [Node<'a>],
    first: Vec<usize>,
    next: Vec<usize>,
    drafts: Vec<Draft>,
}

impl Fold<'_> {
    fn children(&self, i: usize) -> Vec<usize> {
        let mut list = Vec::new();
        let mut child = self.first[i];
        while child != NONE {
            list.push(child);
            child = self.next[child];
        }
        list
    }

    fn role(&self, i: usize) -> Role {
        self.nodes[i].class.role
    }

    fn place_children(&mut self, i: usize, above: Above) {
        for child in self.children(i) {
            self.place(child, above);
        }
    }

    fn join(&mut self, draft: Option<usize>, members: &[usize]) {
        if let Some(draft) = draft {
            self.drafts[draft].members.extend_from_slice(members);
        }
    }

    /// `sh -c`, `npx` and the like, each with a single child, down to what they
    /// are there for.
    fn chain(&self, from: usize) -> Vec<usize> {
        let mut chain = vec![from];
        let mut at = from;
        while matches!(self.role(at), Role::Script | Role::Wrapper | Role::Launcher) {
            let child = self.first[at];
            if child == NONE || self.next[child] != NONE || self.nodes[child].tie != Tie::None {
                break;
            }
            chain.push(child);
            at = child;
        }
        chain
    }

    /// Decide about a process whose parent is not part of a job.
    fn place(&mut self, i: usize, above: Above) {
        let node = &self.nodes[i];
        match node.tie {
            Tie::Cure => return,
            Tie::Above if !matches!(self.role(i), Role::Agent | Role::Editor) => {
                let above =
                    if self.role(i) == Role::Outside { Above::default() } else { Above { shell: true, ..above } };
                return self.place_children(i, above);
            }
            _ => {}
        }

        let chain = self.chain(i);
        let end = chain[chain.len() - 1];
        let shell =
            above.shell || chain.iter().map(|c| self.role(*c)).find(|r| *r != Role::Wrapper) == Some(Role::Script);
        match self.role(end) {
            Role::Agent | Role::Editor => {
                // Some start a second copy of themselves to do the work.
                let same = above.host.filter(|h| {
                    let host = &self.nodes[self.drafts[*h].lead];
                    !shell && host.class.label == self.nodes[end].class.label && host.cwd == self.nodes[end].cwd
                });
                if same.is_some() {
                    self.join(same, &chain);
                    return self.place_children(end, above);
                }
                let id = self.drafts.len();
                let is_agent = self.role(end) == Role::Agent;
                self.draft(end, chain, above);
                let agent = if is_agent { Some(id) } else { above.agent };
                self.place_children(end, Above { host: Some(id), agent, shell: false });
            }
            Role::Mcp if above.host.is_some() => {
                self.join(above.host, &chain);
                self.place_children(end, Above { shell: false, ..above });
            }
            Role::Shell => {
                if self.nodes[end].on_tty {
                    self.draft(end, chain, above);
                } else {
                    self.join(above.host, &chain);
                }
                self.place_children(end, Above { shell: true, ..above });
            }
            Role::Outside => {
                self.join(above.host, &chain[..chain.len() - 1]);
                self.place_children(end, Above::default());
            }
            Role::Part => {
                self.join(above.host, &chain);
                self.place_children(end, above);
            }
            Role::Program | Role::Unknown | Role::Helper if above.host.is_some() && !shell => {
                self.join(above.host, &chain);
                self.place_children(end, above);
            }
            _ if above.host.is_none()
                && self.is_stranger(end)
                && !chain.iter().any(|c| self.role(*c) == Role::Launcher)
                // `watch.sh` with its `inotifywait`.
                && !(self.first[end] == NONE && chain.iter().any(|c| self.nodes[*c].homemade)) =>
            {
                self.place_children(end, Above::default());
            }
            _ => self.job(i, Above { shell, ..above }),
        }
    }

    /// Some program that is nothing of ours. What it starts may be.
    fn is_stranger(&self, i: usize) -> bool {
        let node = &self.nodes[i];
        match self.role(i) {
            Role::Program => !node.in_project,
            Role::Unknown => !node.in_project || node.port.is_none(),
            _ => false,
        }
    }

    fn draft(&mut self, lead: usize, members: Vec<usize>, above: Above) {
        let class = self.nodes[lead].class;
        let serves =
            matches!(class.kind, Kind::Build | Kind::Other) && members.iter().any(|m| self.nodes[*m].port.is_some());
        let kind = if serves { Kind::Server } else { class.kind };
        let (agent, host) = (above.agent, above.host);
        self.drafts.push(Draft { root: members[0], lead, kind, members, agent, host, unknown: false });
    }

    fn job(&mut self, root: usize, above: Above) {
        let mut members = Vec::new();
        let mut elsewhere = Vec::new();
        let mut open = vec![root];
        while let Some(i) = open.pop() {
            // `gradle bootRun` has its daemon run the program.
            let serves = self.role(i) == Role::Program && self.nodes[i].port.is_some() && !self.is_stranger(i);
            let is_guest = serves && self.nodes[root].class.kind == Kind::Service;
            if i != root && (is_guest || self.begins_something_else(i, above)) {
                elsewhere.push(i);
                continue;
            }
            members.push(i);
            let children = self.children(i);
            open.extend(children.into_iter().rev());
        }

        match self.lead(root, &members, above, !elsewhere.is_empty()) {
            Some(lead) => match self.twin(root, lead, above) {
                Some(twin) => self.join(Some(twin), &members),
                None => self.draft(lead, members, above),
            },
            None => match self.homemade(&members).filter(|_| above.host.is_none() && elsewhere.is_empty()) {
                Some(lead) => {
                    let (agent, host, kind) = (above.agent, above.host, Kind::Other);
                    self.drafts.push(Draft { root, lead, kind, members, agent, host, unknown: true });
                }
                None => self.join(above.host, &members),
            },
        }
        for i in elsewhere {
            self.place(i, above);
        }
    }

    /// `worker.py` rather than the `run.sh` that started it.
    fn homemade(&self, members: &[usize]) -> Option<usize> {
        let of = |role: Role| members.iter().copied().find(|m| self.nodes[*m].homemade && self.role(*m) == role);
        of(Role::Program).or_else(|| of(Role::Script))
    }

    fn begins_something_else(&self, i: usize, above: Above) -> bool {
        if self.nodes[i].tie != Tie::None {
            return true;
        }
        let end = *self.chain(i).last().unwrap_or(&i);
        match self.role(end) {
            Role::Agent | Role::Editor | Role::Shell => true,
            Role::Mcp => above.host.is_some(),
            _ => self.role(i) == Role::Outside,
        }
    }

    /// Editors run two of some language servers for the same folder. To a person
    /// that is one.
    fn twin(&self, root: usize, lead: usize, above: Above) -> Option<usize> {
        let node = &self.nodes[lead];
        above.host?;
        self.drafts.iter().position(|d| {
            let other = &self.nodes[d.lead];
            d.kind == Kind::Lsp
                && d.host == above.host
                && other.class.label == node.class.label
                && self.nodes[d.root].ppid == self.nodes[root].ppid
                && other.cwd == node.cwd
        })
    }

    /// The process that names the job, or None if it is not worth a unit.
    ///
    /// One command that starts several servers (`turbo dev`) stays one unit with
    /// all of their ports: it was started as one thing, Ctrl-C ends it as one
    /// thing, and turbo would end or restart the others if one were stopped. Its
    /// name is that of the server on the lowest port, because that is the port
    /// shown next to the name.
    fn lead(&self, root: usize, members: &[usize], above: Above, has_more: bool) -> Option<usize> {
        let find =
            |roles: &[Role]| members.iter().copied().filter(|m| roles.contains(&self.role(*m))).collect::<Vec<_>>();
        // A runner turns whatever it runs into a dev thing. A package manager
        // does too, except that agents run all sorts of small things with them.
        let runs = !find(&[Role::Runner]).is_empty() || (above.host.is_none() && !find(&[Role::Launcher]).is_empty());
        let runs = runs && (above.host.is_none() || above.shell);

        let telling = |i: usize| match self.role(i) {
            Role::Tool | Role::Lsp | Role::Mcp => true,
            Role::Program | Role::Unknown => {
                let node = &self.nodes[i];
                node.port.is_some() && (node.in_project || runs) && (above.host.is_none() || above.shell)
            }
            _ => false,
        };
        let candidates: Vec<usize> = members.iter().copied().filter(|m| telling(*m)).collect();
        let topmost = candidates.iter().copied().filter(|c| !self.is_below(*c, &candidates));
        let best = topmost.min_by_key(|t| {
            let port = members
                .iter()
                .filter(|m| **m == *t || self.is_below(**m, &[*t]))
                .filter_map(|m| self.nodes[*m].port)
                .min();
            (port.map_or(u32::MAX, u32::from), rank(self.nodes[*t].class.kind), self.nodes[*t].start)
        });
        if best.is_some() {
            return best;
        }

        if runs && !has_more {
            // `npm run worker` is "worker.js"; `make` running gcc is "make".
            let below = find(&[Role::Program]).first().copied();
            return below.or_else(|| find(&[Role::Runner]).pop()).or_else(|| find(&[Role::Launcher]).first().copied());
        }
        // Whoever it worked for is gone.
        self.chain(root).last().copied().filter(|end| self.role(*end) == Role::Helper && above.host.is_none())
    }

    fn is_below(&self, i: usize, others: &[usize]) -> bool {
        let mut at = i;
        for _ in 0..self.nodes.len() {
            match self.nodes.binary_search_by_key(&self.nodes[at].ppid, |n| n.pid) {
                Ok(parent) if parent != at => {
                    if others.contains(&parent) {
                        return true;
                    }
                    at = parent;
                }
                _ => return false,
            }
        }
        false
    }
}

/// Which of several names says most.
fn rank(kind: Kind) -> u8 {
    match kind {
        Kind::Server => 0,
        Kind::Test => 1,
        Kind::Build => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::super::names::classify;
    use super::*;
    use std::path::PathBuf;

    struct P {
        pid: u32,
        ppid: u32,
        class: Class,
        tty: bool,
        port: Option<u16>,
        cwd: PathBuf,
        tie: Tie,
    }

    /// `p(pid, ppid, "command line")`, in a project and without a terminal.
    fn p(pid: u32, ppid: u32, line: &str) -> P {
        let args: Vec<String> = match line.split_once("-c '") {
            // One argument in quotes, as the shells have it.
            Some((before, code)) => {
                let before = before.split_whitespace().map(String::from);
                before.chain(["-c".to_string(), code.trim_end_matches('\'').to_string()]).collect()
            }
            None => line.split(' ').map(String::from).collect(),
        };
        let exe = if args[0].starts_with('/') { args[0].clone() } else { format!("/usr/bin/{}", args[0]) };
        P { pid, ppid, class: classify("", &exe, &args), tty: false, port: None, cwd: "/w/shop".into(), tie: Tie::None }
    }

    impl P {
        fn tty(mut self) -> P {
            self.tty = true;
            self
        }
        fn port(mut self, port: u16) -> P {
            self.port = Some(port);
            self
        }
        fn at(mut self, cwd: &str) -> P {
            self.cwd = cwd.into();
            self
        }
        fn tie(mut self, tie: Tie) -> P {
            self.tie = tie;
            self
        }
    }

    /// Each unit as `label kind root: members < agent`, in the order found.
    fn units(table: Vec<P>) -> Vec<String> {
        let nodes: Vec<Node> = table
            .iter()
            .map(|p| Node {
                pid: p.pid,
                ppid: p.ppid,
                start: p.pid as u64,
                class: &p.class,
                on_tty: p.tty,
                port: p.port,
                cwd: Some(&p.cwd),
                in_project: p.cwd.starts_with("/w"),
                homemade: p.cwd.starts_with("/w") && matches!(p.class.role, Role::Program | Role::Script),
                tie: p.tie,
            })
            .collect();
        let drafts = fold(&nodes);
        drafts
            .iter()
            .map(|d| {
                let pids: Vec<String> = d.members.iter().map(|m| nodes[*m].pid.to_string()).collect();
                let mut text = format!("{} {:?}: {}", nodes[d.lead].class.label, d.kind, pids.join(" "));
                assert_eq!(d.members[0], d.root);
                if let Some(agent) = d.agent {
                    text += &format!(" < {}", nodes[drafts[agent].root].pid);
                }
                if d.unknown {
                    text += ", if left alone";
                }
                text
            })
            .collect()
    }

    #[test]
    fn one_command_is_one_unit() {
        let table = vec![
            p(1, 0, "systemd"),
            p(10, 1, "gnome-terminal-server"),
            p(20, 10, "bash").tty(),
            p(30, 20, "npm run dev").tty(),
            p(31, 30, "sh -c 'vite'").tty(),
            p(32, 31, "node /w/shop/node_modules/.bin/vite").tty().port(5173),
            p(33, 32, "/w/shop/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21 --ping").tty(),
        ];
        assert_eq!(units(table), ["bash Shell: 20", "vite Server: 30 31 32 33"]);
    }

    #[test]
    fn an_agent_and_what_it_started() {
        let table = vec![
            p(100, 1, "claude"),
            p(101, 100, "npm exec @upstash/context7-mcp"),
            p(102, 101, "sh -c 'context7-mcp'"),
            p(103, 102, "node /h/_npx/1/node_modules/.bin/context7-mcp").port(4001),
            p(104, 100, "node /h/weather/build/index.js"),
            p(105, 104, "/opt/google/chrome/chrome --headless").port(9222),
            p(106, 105, "/opt/google/chrome/chrome --type=renderer"),
            p(110, 100, "/bin/bash -c 'eval npm run dev'"),
            p(111, 110, "npm run dev"),
            p(112, 111, "sh -c 'next dev'"),
            p(113, 112, "node /w/shop/node_modules/.bin/next dev"),
            p(114, 113, "next-server").port(3000),
            p(120, 100, "/bin/bash -c 'cargo test'"),
            p(121, 120, "cargo test"),
            p(122, 121, "/w/shop/target/debug/deps/shop-0123456789abcdef"),
            p(130, 100, "/bin/bash -c 'git status'"),
            p(131, 130, "git status"),
            p(140, 100, "/bin/bash -c 'python3 app.py'"),
            p(141, 140, "python3 app.py").port(5000),
            p(150, 100, "node /usr/lib/node_modules/typescript-language-server/lib/cli.mjs --stdio"),
            p(151, 150, "node /w/shop/node_modules/typescript/lib/tsserver.js"),
            p(160, 100, "/bin/bash -c 'npm run lint'"),
            p(161, 160, "npm run lint"),
            p(162, 161, "node lint.js"),
        ];
        assert_eq!(
            units(table),
            [
                "claude Agent: 100 101 102 103 104 105 106 130 131 160 161 162",
                "next Server: 110 111 112 113 114 < 100",
                "cargo test Test: 120 121 122 < 100",
                "app.py Server: 140 141 < 100",
                "tsserver Lsp: 150 151 < 100",
            ]
        );
    }

    #[test]
    fn agents_in_agents_and_agents_that_start_themselves_again() {
        let table = vec![
            p(1, 0, "node /usr/lib/node_modules/@openai/codex/bin/codex.js"),
            p(2, 1, "/x/codex").port(1455),
            p(3, 2, "bash -lc 'claude -p hello'"),
            p(4, 3, "claude"),
            p(5, 4, "claude --worktree").at("/w/other"),
        ];
        assert_eq!(units(table), ["codex Agent: 1 2", "claude Agent: 3 4 < 1", "claude Agent: 5 < 3"]);
    }

    #[test]
    fn several_servers_from_one_command() {
        let table = vec![
            p(20, 1, "zsh").tty(),
            p(30, 20, "node /usr/bin/pnpm dev").tty(),
            p(31, 30, "/w/shop/node_modules/turbo-linux-64/bin/turbo dev").tty(),
            p(40, 31, "node /usr/bin/pnpm run dev").tty(),
            p(41, 40, "sh -c 'vite'").tty(),
            p(42, 41, "node /w/shop/node_modules/.bin/vite").tty().port(5173),
            p(50, 31, "node /usr/bin/pnpm run dev").tty(),
            p(51, 50, "node /w/shop/node_modules/.bin/next dev").tty(),
            p(52, 51, "next-server").tty().port(3000),
            p(60, 31, "node server.js").tty().port(4000),
        ];
        assert_eq!(units(table), ["zsh Shell: 20", "next Server: 30 31 40 41 42 50 51 52 60"]);
    }

    #[test]
    fn runners_give_way_to_what_they_run() {
        let name = |table| units(table).join(", ");
        assert_eq!(
            name(vec![p(2, 1, "node /w/node_modules/.bin/nodemon worker.js"), p(3, 2, "node worker.js")]),
            "worker.js Other: 2 3"
        );
        assert_eq!(
            name(vec![p(2, 1, "cargo-watch watch -x run"), p(3, 2, "/w/shop/target/debug/api").port(80)]),
            "api Server: 2 3"
        );
        assert_eq!(name(vec![p(2, 1, "cargo watch -x check")]), "cargo watch Build: 2");
        assert_eq!(name(vec![p(2, 1, "make"), p(3, 2, "gcc -c a.c"), p(4, 3, "cc1 a.c")]), "make Build: 2 3 4");
        assert_eq!(name(vec![p(2, 1, "uv run app.py"), p(3, 2, "python3 app.py").port(8000)]), "app.py Server: 2 3");
        assert_eq!(
            name(vec![p(2, 1, "npm run x"), p(3, 2, "sh -c 'sleep 9'"), p(4, 3, "sleep 9")]),
            "npm Other: 2 3 4"
        );
        // A test run that starts the server it tests.
        let table = vec![
            p(2, 1, "node /w/node_modules/.bin/playwright test"),
            p(3, 2, "node /w/node_modules/.bin/vite").port(5173),
        ];
        assert_eq!(name(table), "playwright Test: 2 3");
        // An unknown script that starts known tools.
        let table = vec![p(2, 1, "node scripts/dev.mjs"), p(3, 2, "node /w/node_modules/.bin/vite").port(5173)];
        assert_eq!(name(table), "vite Server: 2 3");
    }

    #[test]
    fn what_a_gradle_daemon_runs_is_not_part_of_it() {
        let gradle = "java -cp /g/launcher.jar org.gradle.launcher.daemon.bootstrap.GradleDaemon 8.5";
        let table = vec![
            p(2, 1, gradle).at("/home/u/.gradle/daemon/8.5").port(40001),
            p(3, 2, "java -cp /g/w.jar worker.org.gradle.process.internal.worker.GradleWorkerMain"),
            p(4, 2, "java -cp /w/shop/build com.example.ShopApplication").port(8080),
        ];
        assert_eq!(units(table), ["gradle daemon Service: 2 3", "ShopApplication Server: 4"]);
    }

    #[test]
    fn unknown_programs_need_a_port_or_nobody_and_a_project() {
        assert_eq!(units(vec![p(2, 1, "node server.js").port(3000)]), ["server.js Server: 2"]);
        assert!(units(vec![p(2, 1, "node server.js").port(3000).at("/home/u")]).is_empty());
        assert_eq!(units(vec![p(2, 1, "node server.js")]), ["server.js Other: 2, if left alone"]);
        assert!(units(vec![p(2, 1, "node server.js").at("/home/u")]).is_empty());
        assert!(units(vec![p(2, 1, "/usr/bin/something")]).is_empty());
        let table = vec![
            p(2, 1, "bash ./run.sh"),
            p(3, 2, "python3 worker.py"),
            p(4, 3, "/usr/bin/ffmpeg -i x"),
            p(5, 1, "bash ./watch.sh"),
            p(6, 5, "/usr/bin/inotifywait -m src"),
            // Somebody works in there.
            p(7, 1, "python3 terminal.py"),
            p(8, 7, "zsh").tty(),
            // What a container was started with keeps all of its programs apart.
            p(10, 1, "bash ./entrypoint.sh"),
            p(11, 10, "/usr/bin/some-supervisor"),
            p(12, 11, "node /w/node_modules/.bin/vite").port(5173),
            p(13, 11, "node api.js").port(3000),
        ];
        assert_eq!(
            units(table),
            [
                "worker.py Other: 2 3 4, if left alone",
                "watch.sh Other: 5 6, if left alone",
                "zsh Shell: 8",
                "vite Server: 12",
                "api.js Server: 13"
            ]
        );
        assert!(units(vec![p(2, 1, "/usr/bin/evolution").port(3000).at("/")]).is_empty());
        assert_eq!(units(vec![p(2, 1, "/usr/bin/something").port(3000)]), ["something Server: 2"]);
        for desktop in ["firefox", "/opt/google/chrome/chrome", "spotify", "ssh -L 5432:db:5432 box", "tmux"] {
            assert!(units(vec![p(2, 1, desktop).port(5000).tty()]).is_empty(), "{desktop}");
        }
        // A program of the user's that now and then builds something is not
        // part of what it builds.
        let table = vec![p(2, 1, "python3 /home/u/bot.py").at("/home/u"), p(3, 2, "cargo build")];
        assert_eq!(units(table), ["cargo build Build: 3"]);
    }

    #[test]
    fn an_editor_and_its_language_servers() {
        let ts =
            "/usr/share/code/code /usr/share/code/resources/app/extensions/node_modules/typescript/lib/tsserver.js";
        let table = vec![
            p(10, 1, "/usr/share/code/code /w/shop"),
            p(11, 10, "/usr/share/code/code --type=zygote"),
            p(12, 10, "/usr/share/code/code --type=utility"),
            p(13, 12, ts),
            p(14, 12, ts),
            p(15, 12, "/h/.vscode/extensions/rust-lang.rust-analyzer-1/server/rust-analyzer"),
            p(16, 12, "/h/.vscode/extensions/codeium/language_server_linux_x64").port(42100),
            p(20, 12, "zsh -i").tty(),
            p(21, 20, "npm run dev").tty(),
            p(22, 21, "node /w/shop/node_modules/.bin/vite").tty().port(5173),
        ];
        assert_eq!(
            units(table),
            [
                "vs code Editor: 10 11 12 16",
                "tsserver Lsp: 13 14",
                "rust-analyzer Lsp: 15",
                "zsh Shell: 20",
                "vite Server: 21 22"
            ]
        );
    }

    #[test]
    fn a_browser_somebody_uses_is_never_part_of_anything() {
        let chrome = "/opt/google/chrome/chrome";
        let table = vec![
            p(2, 1, "node /w/node_modules/.bin/vite --open").port(5173),
            p(3, 2, "sh /usr/bin/xdg-open http://localhost:5173"),
            p(4, 3, chrome),
            p(5, 4, "/opt/google/chrome/chrome --type=renderer"),
        ];
        assert_eq!(units(table), ["vite Server: 2 3"]);
        let table = vec![p(1, 0, "claude"), p(4, 1, chrome), p(5, 4, "/opt/google/chrome/chrome --type=renderer")];
        assert_eq!(units(table), ["claude Agent: 1"]);
        // One that a test run drives is.
        let table = vec![
            p(2, 1, "node /w/node_modules/.bin/playwright test"),
            p(4, 2, "/opt/google/chrome/chrome --headless"),
            p(5, 4, "/opt/google/chrome/chrome --type=renderer"),
        ];
        assert_eq!(units(table), ["playwright Test: 2 4 5"]);
    }

    #[test]
    fn what_is_left_when_its_owner_is_gone() {
        let table = vec![
            p(1, 0, "systemd"),
            p(2, 1, "sh -c 'context7-mcp'"),
            p(3, 2, "node /h/_npx/1/node_modules/.bin/context7-mcp"),
            p(4, 1, "/home/u/.cache/ms-playwright/chromium-1/chrome-linux/chrome --headless").at("/home/u"),
            p(5, 1, "/w/shop/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21"),
            p(6, 1, "bash -c 'sleep 100'"),
            p(7, 6, "sleep 100"),
        ];
        assert_eq!(
            units(table),
            [
                "context7-mcp Other: 2 3",
                "headless chrome Test: 4",
                "esbuild Build: 5",
                "bash -c Other: 6 7, if left alone"
            ]
        );
    }

    #[test]
    fn cure_and_what_started_it() {
        let table = vec![
            p(1, 0, "claude").tie(Tie::Above),
            p(2, 1, "/bin/bash -c 'cure'").tie(Tie::Above),
            p(3, 2, "/w/target/debug/cure").tie(Tie::Cure).port(1),
            p(4, 3, "git status"),
            p(5, 2, "node /w/node_modules/.bin/vite").port(5173),
        ];
        assert_eq!(units(table), ["claude Agent: 1", "vite Server: 5 < 1"]);
    }

    #[test]
    fn a_table_that_makes_no_sense() {
        assert!(units(vec![]).is_empty());
        // Read while pids were being reused: a circle, and a process that is its own parent.
        let table = vec![
            p(2, 3, "node /w/node_modules/.bin/vite"),
            p(3, 2, "node /w/node_modules/.bin/vite"),
            p(4, 4, "claude"),
        ];
        assert_eq!(units(table), ["claude Agent: 4"]);
    }
}
