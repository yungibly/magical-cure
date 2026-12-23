//! From a command line to the name a developer would use, and the part the
//! process plays. Names are compared whole, never searched for inside others:
//! `nil` is a language server, `vanilla` is not.

use super::table::is_installed;
use crate::model::Kind;
use std::borrow::Cow;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// claude, codex, ...
    Agent,
    Editor,
    /// A language server.
    Lsp,
    /// An MCP server: belongs to the agent that uses it.
    Mcp,
    /// A tool people know by name: vite, pytest.
    Tool,
    /// Starts another program again and again, or several at once: nodemon,
    /// turbo, make. Gives its name only if nothing below it has a better one.
    Runner,
    /// npm, uv, `bun run`: as `Runner`, but it says even less.
    Launcher,
    /// `sh -c ...` or a shell script. Never a name.
    Script,
    /// env, timeout, bwrap: runs one other program. Never a name.
    Wrapper,
    /// A shell that waits for commands.
    Shell,
    /// Works for whatever started it: `esbuild --service`, rustc. Left alone, it
    /// is still worth a mention.
    Helper,
    /// The same, but never a thing of its own.
    Part,
    /// Somebody's own script or binary.
    Program,
    /// An installed program we know nothing about.
    Unknown,
    /// Terminals, browsers, ssh, the desktop: not ours to list, nor part of
    /// anything that is.
    Outside,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    pub role: Role,
    pub kind: Kind,
    pub label: Cow<'static, str>,
    /// For what we know nothing about: the script or program file. None if it
    /// was given code instead.
    pub file: Option<String>,
}

fn class(role: Role, kind: Kind, label: impl Into<Cow<'static, str>>) -> Class {
    Class { role, kind, label: label.into(), file: None }
}

fn own(file: &str, label: String) -> Class {
    Class { file: Some(file.trim_start_matches("file://").to_string()), ..class(Role::Program, Kind::Other, label) }
}

/// `comm` is the kernel's name for the process, `exe` the path of its program,
/// empty if unknown.
pub fn classify(comm: &str, exe: &str, args: &[String]) -> Class {
    let words = words(args);
    let Some((first, rest)) = words.split_first() else {
        return class(Role::Unknown, Kind::Other, comm.to_string());
    };
    let name = base(first);
    let exe_name = base(exe);

    if is_in(SHELLS, &name) {
        return match shell_script(rest) {
            None => class(Role::Shell, Kind::Shell, name),
            Some("") => class(Role::Script, Kind::Shell, format!("{name} -c")),
            Some(file) => Class { role: Role::Script, kind: Kind::Shell, ..own(file, file_name(file).to_string()) },
        };
    }
    if is_in(WRAPPERS, &name) {
        return class(Role::Wrapper, Kind::Other, name);
    }

    let parts = ["renderer", "utility", "zygote", "gpu-process", "broker"];
    if rest.iter().any(|a| a.strip_prefix("--type=").is_some_and(|t| parts.contains(&t))) {
        // One of the many processes of a browser or an Electron program.
        return class(Role::Part, Kind::Other, name);
    }

    // Editors run their extensions' scripts with their own binary.
    let own_script = |a: &&&str| a.contains("/resources/app/") || a.contains("/extensions/");
    let script = rest.iter().filter(own_script).find(|a| a.starts_with('/') && has_script_ending(a));
    if let (Some(path), Some(_)) = (script, find(EDITORS, &name).or_else(|| find(EDITORS, &exe_name))) {
        let found = by_script(path, &[]);
        let role = if found.role == Role::Lsp { Role::Lsp } else { Role::Part };
        return Class { role, ..found };
    }

    if is_in(BROWSERS, &name) || is_in(BROWSERS, &exe_name) {
        return match is_driven(exe, rest) {
            true => class(Role::Helper, Kind::Test, browser_label(&name, rest)),
            false => class(Role::Outside, Kind::Other, name),
        };
    }

    let language = language(&name).or_else(|| match tool(&name, rest) {
        // A program that wrote a title over its arguments: `next-server (v15)`.
        None if find(AGENTS, &name).is_none() && find(EDITORS, &name).is_none() => language(&exe_name),
        _ => None,
    });
    if let Some(language) = language {
        if let Some(found) = by_language(language, exe, &words) {
            return found;
        }
    }

    let in_claude = exe.contains("/claude/versions/").then_some("claude");
    let agent = find(AGENTS, &name).or_else(|| find(AGENTS, &exe_name)).or(in_claude).or_else(|| find(AGENTS, comm));
    if let Some(label) = agent {
        return agent_class(label, rest);
    }
    if let Some(label) = find(EDITORS, &name).or_else(|| find(EDITORS, &exe_name)) {
        return class(Role::Editor, Kind::Editor, label);
    }
    if is_in(OUTSIDE, &name) || is_in(OUTSIDE, &exe_name) {
        return class(Role::Outside, Kind::Other, name);
    }
    if let Some(found) = tool(&name, rest).or_else(|| tool(&exe_name, rest)) {
        return found;
    }
    if is_mcp(&name) {
        return class(Role::Mcp, Kind::Other, name);
    }
    if let Some(found) = test_binary(exe) {
        return found;
    }
    let shown = file_name(first).trim_start_matches('-').to_string();
    // A script that gave itself a title is still a script, wherever node is.
    match language {
        Some(_) => class(Role::Program, Kind::Other, shown),
        None if exe.is_empty() || is_installed(Path::new(exe)) => class(Role::Unknown, Kind::Other, shown),
        None => own(exe, shown),
    }
}

/// The arguments, or the words of the title that was written over them.
fn words(args: &[String]) -> Vec<&str> {
    match args {
        // A path may have blanks in it. Chrome writes one with arguments.
        [title] if title.contains(' ') && (!title.starts_with('/') || title.contains(" --")) => {
            title.split_ascii_whitespace().collect()
        }
        _ => args.iter().map(String::as_str).collect(),
    }
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// `-/usr/bin/Vite` -> `vite`, `postgres:` -> `postgres`, `[celeryd:` -> `celeryd`
fn base(path: &str) -> String {
    file_name(path).trim_start_matches(['-', '[', '(']).trim_end_matches([':', ')', ']']).to_ascii_lowercase()
}

/// Looks a name up in a table of lines like `vim: vim vi gvim`: what stands in
/// front is what people call the program. Without that, each name in the line
/// is the one people use.
fn find(table: &'static str, name: &str) -> Option<&'static str> {
    // Most names are in no table, and to see that is much quicker this way.
    if !table.contains(name) {
        return None;
    }
    table.lines().find_map(|line| match line.split_once(": ") {
        Some((label, names)) => names.split(' ').any(|n| n == name).then(|| label.trim_start()),
        None => line.split_whitespace().find(|n| *n == name),
    })
}

fn is_in(table: &'static str, name: &str) -> bool {
    find(table, name).is_some()
}

// ---------------------------------------------------------------- shells

const SHELLS: &str = "sh bash zsh fish dash ash ksh mksh tcsh csh nu xonsh elvish pwsh";

/// None for `bash`, `zsh -il`, which wait for commands; `dev.sh` for `bash dev.sh`;
/// nothing for `sh -c ...`.
fn shell_script<'a>(rest: &[&'a str]) -> Option<&'a str> {
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file" | "--rcs" | "-C" | "--init-command" | "--config"
            | "--env-config" => {
                args.next();
            }
            "--command" | "-Command" | "-File" | "--commands" => return Some(""),
            a if a.starts_with("--") => {}
            a if a.starts_with('-') || a.starts_with('+') => {
                if a.contains('c') {
                    return Some("");
                }
            }
            file => return Some(file),
        }
    }
    None
}

const WRAPPERS: &str = "
    env setsid nohup nice ionice chrt taskset timeout stdbuf unbuffer time script xargs sudo doas flock prlimit
    dotenv dotenvx cross-env cross-env-shell env-cmd direnv nix nix-shell devbox mise asdf rtx volta volta-shim fnm
    proto rustup infisical doppler op chamber aws-vault strace ltrace rr valgrind bwrap firejail codex-linux-sandbox
    xvfb-run dbus-run-session";

// ------------------------------------------------- agents, editors, the rest

const AGENTS: &str = "
    claude: claude claude-code @anthropic-ai/claude-code
    codex: codex @openai/codex
    opencode: opencode opencode-ai
    gemini: gemini gemini-cli @google/gemini-cli
    aider: aider aider-chat
    amp: amp @sourcegraph/amp
    crush: crush @charmland/crush
    copilot: copilot @github/copilot
    qwen: qwen qwen-code @qwen-code/qwen-code
    pi: pi pi-coding-agent @mariozechner/pi-coding-agent
    auggie: auggie @augmentcode/auggie
    kilocode: kilo kilocode @kilocode/cli
    kimi: kimi kimi-cli
    kiro: kiro-cli qchat
    vibe: vibe mistral-vibe
    cursor-agent goose droid cline plandex openhands codebuff gptme";

/// The same program can also be told to be something else.
fn agent_class(label: &'static str, rest: &[&str]) -> Class {
    match rest.iter().find(|a| !a.starts_with('-')) {
        _ if rest.contains(&"--chrome-native-host") => class(Role::Part, Kind::Other, label),
        Some(&"mcp" | &"mcp-server") => class(Role::Mcp, Kind::Other, format!("{label} mcp")),
        _ => class(Role::Agent, Kind::Agent, label),
    }
}

const EDITORS: &str = "
    vs code: code code-insiders code-oss code-server codium vscodium
    zed: zed zed-editor zeditor zed-remote-server
    vim: vim vi gvim vimx vim.basic vim.tiny vim.gtk3
    nvim: nvim nvim-qt neovide
    emacs: emacs emacs-gtk emacs-nox emacs-pgtk emacsclient
    helix: hx helix
    kakoune: kak
    sublime text: subl sublime_text
    idea: idea idea64 idea.sh
    webstorm: webstorm webstorm64
    pycharm: pycharm pycharm64
    goland: goland goland64
    rustrover: rustrover rustrover64
    clion: clion clion64
    phpstorm: phpstorm phpstorm64
    rubymine: rubymine rubymine64
    android studio: studio studio64 android-studio
    editor: gedit gnome-text-editor kate
    cursor windsurf kiro trae positron antigravity nano micro lapce";

const BROWSERS: &str = "
    chrome google-chrome google-chrome-stable chromium chromium-browser headless_shell chrome-headless-shell firefox
    firefox-bin firefox-esr librewolf zen zen-bin brave brave-browser msedge microsoft-edge opera vivaldi vivaldi-bin
    epiphany minibrowser";

/// Is a program at the wheel of this browser, rather than a person?
fn is_driven(exe: &str, rest: &[&str]) -> bool {
    ["/ms-playwright/", "/puppeteer/", "chrome-headless-shell", "headless_shell"].iter().any(|p| exe.contains(p))
        || rest.iter().any(|a| {
            let flag = a.trim_start_matches('-').split('=').next().unwrap_or("");
            a.starts_with('-')
                && matches!(
                    flag,
                    "headless"
                        | "enable-automation"
                        | "remote-debugging-pipe"
                        | "remote-debugging-port"
                        | "marionette"
                        | "juggler"
                        | "juggler-pipe"
                )
        })
}

fn browser_label(name: &str, rest: &[&str]) -> &'static str {
    let headless = name.contains("headless") || rest.iter().any(|a| a.starts_with("--headless") || *a == "-headless");
    match (name.starts_with("firefox"), headless) {
        (false, true) => "headless chrome",
        (true, true) => "headless firefox",
        (false, false) => "test chrome",
        (true, false) => "test firefox",
    }
}

/// Terminals and what keeps them open; the way in and out of the machine; what
/// starts programs on purpose; desktop programs that listen on a port or may be
/// started from a checkout.
const OUTSIDE: &str = "
    gnome-terminal-server gnome-terminal kgx ptyxis ptyxis-agent kitty kitten alacritty wezterm wezterm-gui
    wezterm-mux-server foot footclient ghostty konsole xterm uxterm urxvt urxvtd st tilix terminator xfce4-terminal rio
    warp warp-terminal tabby hyper contour tmux screen zellij dtach abduco ttyd
    sshd sshd-session sshd-auth ssh ssh-agent autossh mosh-server mosh-client et etserver etterminal login su agetty
    systemd init sd-pam tini dumb-init docker-init catatonit supervisord pm2 cron crond atd runsv runsvdir s6-svscan
    s6-supervise containerd-shim containerd-shim-runc-v2 conmon docker-proxy slirp4netns pasta rootlesskit
    gnome-shell plasmashell kwin_wayland xorg xwayland sway hyprland nautilus dolphin thunderbird discord slack spotify
    steam obsidian signal-desktop telegram-desktop zoom teams 1password dropbox syncthing vlc mpv gimp blender
    soffice.bin oosplash claude-desktop chatgpt postman insomnia dbeaver docker-desktop jetbrains-toolbox";

/// `context7-mcp`, `mcp_server_git`, `@modelcontextprotocol/server-github`
fn is_mcp(name: &str) -> bool {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| matches!(word, "mcp" | "mcpserver" | "fastmcp" | "modelcontextprotocol"))
}

// ------------------------------------------------------------- interpreters

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    Node,
    Bun,
    Deno,
    Python,
    Ruby,
    Php,
    Perl,
    Java,
    Dotnet,
    Erlang,
}

fn language(name: &str) -> Option<Language> {
    let plain = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
    Some(match plain {
        "node" | "nodejs" | "node-mainthread" => Language::Node,
        "bun" => Language::Bun,
        "deno" => Language::Deno,
        "python" | "pypy" | "pythonw" => Language::Python,
        "ruby" | "jruby" | "truffleruby" => Language::Ruby,
        "php" => Language::Php,
        "perl" => Language::Perl,
        "java" => Language::Java,
        "dotnet" => Language::Dotnet,
        "beam.smp" | "beam" | "erl" => Language::Erlang,
        _ => return None,
    })
}

fn by_language(language: Language, exe: &str, words: &[&str]) -> Option<Class> {
    let (name, rest) = (words[0], &words[1..]);
    // `node (vitest 2)`, and titles without the name of the interpreter in them.
    if let Some(title) = rest.first().filter(|w| w.starts_with('(')) {
        if let Some(found) = tool(&base(title), &rest[1..]) {
            return Some(found);
        }
    }
    if self::language(&base(name)) != Some(language) {
        return None;
    }
    let found = match language {
        Language::Node => node(rest),
        Language::Bun => bun(rest),
        Language::Deno => deno(rest),
        Language::Python => python(exe, rest),
        Language::Ruby => match operand(rest, &["-I", "-r", "-C", "-E", "-e"]) {
            Some((path, rest)) => Some(by_script(path, rest)),
            None => Some(nameless("ruby")),
        },
        Language::Perl => match operand(rest, &["-I", "-e"]) {
            Some((path, rest)) => Some(by_script(path, rest)),
            None => Some(nameless("perl")),
        },
        Language::Php => match operand(rest, &["-d", "-c", "-r"]) {
            _ if rest.contains(&"-S") => Some(class(Role::Tool, Kind::Server, "php -S")),
            Some((path, ["serve", ..])) if base(path) == "artisan" => Some(class(Role::Tool, Kind::Server, "laravel")),
            Some((path, rest)) => Some(by_script(path, rest)),
            None => Some(nameless("php")),
        },
        Language::Java => Some(java(rest)),
        Language::Dotnet => Some(dotnet(rest)),
        Language::Erlang => Some(erlang(rest)),
    }?;
    // `node .`
    let says_nothing = found.label.chars().all(|c| c == '.');
    Some(if says_nothing { class(found.role, found.kind, base(name)) } else { found })
}

/// An interpreter that was given code instead of a file.
fn nameless(name: &'static str) -> Class {
    class(Role::Program, Kind::Other, name)
}

/// The first argument that is not a flag, and what follows it. `takes_value`
/// are the flags whose value is a separate argument.
fn operand<'a, 'b>(rest: &'a [&'b str], takes_value: &[&str]) -> Option<(&'b str, &'a [&'b str])> {
    let mut i = 0;
    while let Some(arg) = rest.get(i) {
        if takes_value.contains(arg) {
            i += 2;
        } else if arg.starts_with('-') || arg.is_empty() {
            i += 1;
        } else {
            return Some((arg, &rest[i + 1..]));
        }
    }
    None
}

const NODE_VALUES: [&str; 14] = [
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "-C",
    "--conditions",
    "--env-file",
    "--title",
    "-e",
    "--eval",
    "-p",
    "--print",
    "--preload",
];

fn node(rest: &[&str]) -> Option<Class> {
    match operand(rest, &NODE_VALUES) {
        _ if rest.contains(&"--test") => Some(class(Role::Tool, Kind::Test, "node --test")),
        Some((path, rest)) => Some(by_script(path, rest)),
        None => Some(nameless("node")),
    }
}

fn bun(rest: &[&str]) -> Option<Class> {
    let (first, after) = operand(rest, &NODE_VALUES)?;
    let (what, after) = match first {
        "test" => return Some(class(Role::Tool, Kind::Test, "bun test")),
        "run" | "x" => match operand(after, &NODE_VALUES) {
            Some(found) => found,
            None => return Some(class(Role::Launcher, Kind::Other, "bun")),
        },
        _ => (first, after),
    };
    if has_script_ending(what) || what.contains('/') {
        return Some(by_script(what, after));
    }
    // `bun run dev`. `bun --bun vite` stays one process, so say what it runs.
    let known = tool(what, after).filter(|c| c.role == Role::Tool);
    let (kind, label) = known.map_or((Kind::Other, "bun".into()), |c| (c.kind, c.label));
    Some(class(Role::Launcher, kind, label))
}

fn deno(rest: &[&str]) -> Option<Class> {
    let (verb, after) = operand(rest, &[])?;
    Some(match verb {
        "lsp" => class(Role::Lsp, Kind::Lsp, "deno lsp"),
        "test" | "bench" => class(Role::Tool, Kind::Test, "deno test"),
        "task" | "x" | "install" => class(Role::Launcher, Kind::Other, "deno"),
        "run" | "serve" => match operand(after, &[]) {
            Some((path, rest)) => by_script(path.trim_start_matches("npm:").trim_start_matches("jsr:"), rest),
            None => nameless("deno"),
        },
        path => by_script(path, after),
    })
}

fn python(exe: &str, rest: &[&str]) -> Option<Class> {
    let mut i = 0;
    while let Some(arg) = rest.get(i) {
        let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) else {
            if arg.starts_with("--") {
                i += 1;
                continue;
            }
            return Some(python_script(arg, &rest[i + 1..]));
        };
        // Short flags can be joined: `-um http.server`.
        match flags.find(['c', 'm', 'X', 'W']) {
            None => i += 1,
            Some(at) => {
                let joined = &flags[at + 1..];
                let (value, next) = if joined.is_empty() { (*rest.get(i + 1)?, i + 2) } else { (joined, i + 1) };
                match flags.as_bytes()[at] {
                    b'm' => return Some(python_module(exe, value, &rest[next..])),
                    b'c' if value.contains("multiprocessing") => {
                        return Some(class(Role::Helper, Kind::Other, "python worker"));
                    }
                    b'c' => return Some(nameless("python")),
                    _ => i = next,
                }
            }
        }
    }
    Some(nameless("python"))
}

fn python_script(path: &str, rest: &[&str]) -> Class {
    if matches!(file_name(path), "manage.py" | "django-admin" | "django-admin.py") {
        match operand(rest, &[]) {
            Some(("runserver" | "runserver_plus", _)) => return class(Role::Tool, Kind::Server, "django"),
            Some(("test", _)) => return class(Role::Tool, Kind::Test, "django test"),
            _ => {}
        }
    }
    by_script(path, rest)
}

fn python_module(exe: &str, module: &str, rest: &[&str]) -> Class {
    match module {
        "http.server" => return class(Role::Tool, Kind::Server, "http.server"),
        // These run another module or script, named further on.
        "debugpy" | "coverage" | "cProfile" | "pdb" | "torch.distributed.run" => {
            if let Some(at) = rest.iter().position(|a| *a == "-m" || a.ends_with(".py")) {
                if let Some(found) = python(exe, &rest[at..]) {
                    return found;
                }
            }
        }
        _ => {}
    }
    // `uvicorn`, `pytest`, `celery.bin.celery`, `mcp_server_git`
    let module = module.trim_end_matches(".__main__");
    let top = module.split('.').next().unwrap_or(module);
    if let Some(label) = find(AGENTS, module) {
        return agent_class(label, rest);
    }
    if is_mcp(module) {
        return class(Role::Mcp, Kind::Other, module.to_string());
    }
    let known = tool(module, rest).or_else(|| tool(top, rest));
    known.unwrap_or_else(|| class(Role::Program, Kind::Other, module.to_string()))
}

fn java(rest: &[&str]) -> Class {
    let jar = rest.iter().position(|a| *a == "-jar").and_then(|i| rest.get(i + 1));
    let main = operand(rest, &["-cp", "-classpath", "--class-path", "-p", "--module-path", "--add-modules", "-m"]);
    let what = jar.copied().or(main.map(|(class, _)| class)).unwrap_or("java");
    let all = |s: &str| rest.iter().any(|a| a.contains(s));
    match what {
        w if w.ends_with("GradleDaemon") => class(Role::Tool, Kind::Service, "gradle daemon"),
        w if w.ends_with("KotlinCompileDaemon") => class(Role::Tool, Kind::Service, "kotlin daemon"),
        w if w.ends_with("GradleWrapperMain") || w.ends_with("gradle-wrapper.jar") || w.ends_with("GradleMain") => {
            class(Role::Runner, Kind::Build, "gradle")
        }
        w if w.ends_with("plexus.classworlds.launcher.Launcher") => class(Role::Runner, Kind::Build, "maven"),
        w if w.contains("org.eclipse.equinox.launcher") => class(Role::Lsp, Kind::Lsp, "jdtls"),
        w if w.starts_with("com.intellij") || w.starts_with("com.jetbrains") => {
            class(Role::Editor, Kind::Editor, "idea")
        }
        w if w.contains("kafka.Kafka") => class(Role::Tool, Kind::Service, "kafka"),
        w if w.contains("elasticsearch") => class(Role::Tool, Kind::Service, "elasticsearch"),
        w if w.contains("DynamoDBLocal") => class(Role::Tool, Kind::Service, "dynamodb"),
        w if w.contains("sbt-launch") || all("sbt.launcher") => class(Role::Runner, Kind::Build, "sbt"),
        w if w.contains("kotlin-language-server") => class(Role::Lsp, Kind::Lsp, "kotlin-language-server"),
        w if w.starts_with("scala.meta.metals") => class(Role::Lsp, Kind::Lsp, "metals"),
        w if w.contains("cloud-firestore-emulator") || w.contains("firebase-database-emulator") => {
            class(Role::Tool, Kind::Server, "firebase")
        }
        w if w.ends_with(".jar") => own(w, file_name(w).to_string()),
        w => class(Role::Program, Kind::Other, w.rsplit(['.', '/']).next().unwrap_or(w).to_string()),
    }
}

fn dotnet(rest: &[&str]) -> Class {
    match operand(rest, &["--runtimeconfig", "--depsfile"]) {
        Some(("run", _)) => class(Role::Runner, Kind::Build, "dotnet run"),
        Some(("watch", _)) => class(Role::Runner, Kind::Build, "dotnet watch"),
        Some(("test" | "vstest", _)) => class(Role::Tool, Kind::Test, "dotnet test"),
        Some(("exec", after)) => dotnet(after),
        Some((path, _)) if path.ends_with(".dll") => match file_name(path).trim_end_matches(".dll") {
            // Both stay around after a build to make the next one faster.
            "MSBuild" => class(Role::Tool, Kind::Build, "msbuild"),
            "VBCSCompiler" => class(Role::Tool, Kind::Build, "roslyn compiler"),
            "OmniSharp" => class(Role::Lsp, Kind::Lsp, "omnisharp"),
            "Microsoft.CodeAnalysis.LanguageServer" => class(Role::Lsp, Kind::Lsp, "roslyn"),
            name => own(path, name.to_string()),
        },
        Some((verb, _)) => class(Role::Tool, Kind::Build, format!("dotnet {verb}")),
        None => nameless("dotnet"),
    }
}

fn erlang(rest: &[&str]) -> Class {
    let has = |word: &str| rest.contains(&word);
    let mentions = |part: &str| rest.iter().any(|a| a.contains(part));
    match () {
        _ if has("phx.server") => class(Role::Tool, Kind::Server, "phoenix"),
        _ if mentions("elixir-ls") || mentions("elixir_ls") || mentions("ElixirLS") => {
            class(Role::Lsp, Kind::Lsp, "elixir-ls")
        }
        _ if mentions("erlang_ls") => class(Role::Lsp, Kind::Lsp, "erlang-ls"),
        _ if mentions("rabbit") => class(Role::Tool, Kind::Service, "rabbitmq"),
        _ if has("mix") && has("test") => class(Role::Tool, Kind::Test, "mix test"),
        _ if has("mix") => class(Role::Program, Kind::Other, "mix"),
        _ => nameless("erlang"),
    }
}

fn has_script_ending(path: &str) -> bool {
    let ending = file_name(path).rsplit_once('.').map_or("", |(_, e)| e);
    matches!(ending, "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "tsx" | "jsx" | "py" | "rb" | "php" | "pl" | "wasm")
}

/// The name of a script: of the package it comes from, or of the file.
fn by_script(path: &str, rest: &[&str]) -> Class {
    let parts = parts(path);
    let file = parts.last().copied().unwrap_or(path);
    let stem = stem(file);
    let lower = stem.to_ascii_lowercase();

    let package = parts.iter().rposition(|p| *p == "node_modules").map(|i| &parts[i + 1..]).filter(|p| p.len() > 1);
    let package = package.map(|p| match p[0] {
        ".bin" => p[1].to_string(),
        scope if scope.starts_with('@') => format!("{scope}/{}", p[1]),
        name => name.to_string(),
    });
    // Without a package, the folder says more than `index.js` does.
    let folder = || parts.iter().rev().skip(1).find(|p| !is_generic_folder(p)).map(|p| p.to_ascii_lowercase());
    let from = package.clone().or_else(folder).unwrap_or_default();

    if is_generic(&lower) || package.is_some() {
        // Somebody's project may be called `gemini`; `gemini-cli` is no accident.
        let certain = package.is_some() || from == "claude" || from.contains('-');
        if let Some(label) = find(AGENTS, &from).filter(|_| certain) {
            return agent_class(label, rest);
        }
        if is_mcp(&from) {
            let short = from.trim_start_matches('@').to_string();
            return class(Role::Mcp, Kind::Other, short);
        }
    }
    // Installed programs have no ending. `pi.py` is about circles.
    if let Some(label) = find(AGENTS, &lower).filter(|_| !has_script_ending(file)) {
        return agent_class(label, rest);
    }
    if parts.contains(&"nx") && parts.windows(2).any(|w| w == ["src", "daemon"]) {
        return class(Role::Tool, Kind::Build, "nx daemon");
    }
    if parts.iter().any(|p| matches!(*p, ".vscode-server" | ".cursor-server" | ".windsurf-server" | ".vscode-remote"))
        && !parts.contains(&"extensions")
    {
        return class(Role::Editor, Kind::Editor, "vs code");
    }
    if parts.iter().any(|p| p.starts_with("ms-python.vscode-pylance")) {
        return class(Role::Lsp, Kind::Lsp, "pylance");
    }
    if !is_generic(&lower) {
        // `serve.ts` and `task.py` are somebody's own, whatever they are called.
        let vendored = package.is_some()
            || !has_script_ending(file)
            || is_installed(Path::new(path))
            || ["/.yarn/", "/corepack/", "/extensions/", "/resources/app/"].iter().any(|p| path.contains(p));
        if let Some(found) = tool(&lower, rest).filter(|_| vendored) {
            return found;
        }
        if is_mcp(&lower) {
            return class(Role::Mcp, Kind::Other, stem.to_string());
        }
        if is_in(WRAPPERS, &lower) {
            return class(Role::Wrapper, Kind::Other, lower);
        }
    }
    if let Some(package) = package {
        return package_tool(&package, rest).unwrap_or_else(|| own(path, package));
    }

    let relative = !path.starts_with('/') && !path.starts_with("file:");
    let label = match parts.iter().rev().skip(1).find(|p| !is_generic_folder(p)) {
        // `apps/api/src/index.ts` is "api". Of an absolute path we cannot tell
        // where the project begins, and its folder is shown elsewhere.
        Some(folder) if relative && is_generic(&lower) => folder.to_string(),
        _ => file.to_string(),
    };
    if is_installed(Path::new(path)) {
        return class(Role::Unknown, Kind::Other, label);
    }
    own(path, label)
}

/// The parts of a path, with `.` and `..` worked out: `.bin/../vite/bin/vite.js`
/// is how pnpm starts things.
fn parts(path: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for part in path.trim_start_matches("file://").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts
}

fn stem(file: &str) -> &str {
    let stem = if has_script_ending(file) { file.rsplit_once('.').map_or(file, |(s, _)| s) } else { file };
    // `.yarn/releases/yarn-4.1.0.cjs`
    match stem.split_once('-') {
        Some((name, version)) if version.starts_with(|c: char| c.is_ascii_digit()) => name,
        _ => stem,
    }
}

/// File names that say nothing about the program.
fn is_generic(stem: &str) -> bool {
    matches!(
        stem,
        "index" | "main" | "__main__" | "cli" | "bin" | "start" | "run" | "worker" | "process" | "dist" | "bundle"
    )
}

fn is_generic_folder(name: &str) -> bool {
    matches!(
        name,
        "src"
            | "dist"
            | "build"
            | "lib"
            | "libexec"
            | "bin"
            | "out"
            | "output"
            | "esm"
            | "cjs"
            | "node"
            | "js"
            | "release"
            | "debug"
            | "versions"
            | "current"
            | "scripts"
    ) || name.starts_with(|c: char| c.is_ascii_digit())
}

/// Packages that are called something else than the tool in them.
const PACKAGES: &str = "
    ng: @angular/cli @angular/build
    remix: @remix-run/dev
    react-router: @react-router/dev
    svelte-kit: @sveltejs/kit
    playwright: @playwright/test playwright-core
    vue-cli-service: @vue/cli-service
    docusaurus: @docusaurus/core
    nest: @nestjs/cli
    tailwindcss: @tailwindcss/cli
    storybook: @storybook/cli
    eleventy: @11ty/eleventy
    npm-run-all: npm-run-all2
    inngest: inngest-cli
    firebase: firebase-tools
    react-scripts: react-dev-utils
    tsc: typescript";

fn package_tool(package: &str, rest: &[&str]) -> Option<Class> {
    let short = package.rsplit('/').next().unwrap_or(package);
    tool(find(PACKAGES, package).unwrap_or(package), rest).or_else(|| tool(short, rest))
}

/// `target/debug/deps/api-0123456789abcdef`, `/tmp/go-build1/b001/api.test`
fn test_binary(exe: &str) -> Option<Class> {
    let name = file_name(exe);
    if exe.contains("/target/") && exe.contains("/deps/") {
        let (name, hash) = name.rsplit_once('-')?;
        let is_hash = hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        return is_hash.then(|| class(Role::Tool, Kind::Test, format!("{name} tests")));
    }
    (exe.contains("/go-build") && name.ends_with(".test")).then(|| class(Role::Tool, Kind::Test, name.to_string()))
}

// -------------------------------------------------------------------- tools

/// Everything with a name of its own that is the same whatever it is told to do.
const TOOLS: &[(Role, Kind, &str)] = &[
    (Role::Launcher, Kind::Other, "
        npm: npm npm-cli
        npx: npx npx-cli
        pnpm: pnpm pnpx pnpm-exec
        yarn: yarn yarnpkg
        bun: bunx
        uv: uv uvx
        conda: conda mamba micromamba
        bundler: bundle bundler
        corepack poetry pdm pipenv hatch rye pipx pixi composer"),
    (Role::Runner, Kind::Build, "
        concurrently: concurrently conc
        npm-run-all: npm-run-all run-p run-s
        vercel: vercel vc
        netlify: netlify ntl
        make: make gmake
        maven: mvn mvnw
        gradle: gradle gradlew
        ts-node: ts-node ts-node-dev tsnd
        bazel: bazel bazelisk
        nodemon turbo nx lerna wireit foreman overmind hivemind honcho goreman process-compose mprocs tilt skaffold just
        task mage rake invoke tsx vite-node node-dev watchexec watchfiles watchmedo entr bacon air reflex gow modd cmake
        ninja wasm-pack"),
    (Role::Tool, Kind::Server, "
        next: next next-server
        nuxt: nuxt nuxi
        remix: remix remix-serve
        react-router: react-router react-router-serve
        webpack: webpack-dev-server
        storybook: storybook start-storybook sb
        angular: ng
        vue: vue-cli-service
        react-scripts: react-scripts craco
        celery: celery celeryd
        jupyter: jupyter jupyter-lab jupyter-notebook jupyter-server
        sphinx: sphinx-autobuild
        dioxus: dx
        vite astro svelte-kit rsbuild parcel gatsby docusaurus vitepress eleventy expo metro react-native ionic nest
        wrangler miniflare firebase supabase convex partykit inngest stripe ngrok cloudflared prisma drizzle-kit
        http-server serve live-server browser-sync json-server uvicorn gunicorn hypercorn daphne granian fastapi flask
        streamlit gradio tensorboard mlflow mkdocs rails puma unicorn sidekiq jekyll rackup hugo zola mdbook caddy trunk
        tauri electron-vite electron-forge"),
    (Role::Helper, Kind::Server, "workerd"),
    (Role::Tool, Kind::Other, "electron"),
    (Role::Helper, Kind::Other, "
        jupyter kernel: ipykernel_launcher
        jest-worker tinypool piscina workerpool thread-loader"),
    (Role::Tool, Kind::Build, "
        tsc: tsc tsgo vue-tsc
        tailwind: tailwindcss tailwind
        flutter: dart flutter
        buck2: buck2d
        webpack: webpack webpack-cli
        rspack esbuild rollup tsup tsdown swc sass postcss gulp grunt graphql-codegen eslint prettier mypy zig ruff biome
        eslint_d prettierd"),
    (Role::Helper, Kind::Build, "
        compiler: rustc rustdoc cc cc1 cc1plus collect2 ld lld ld.lld rust-lld mold as gcc g++ c++ clang clang++ \
        clang-driver clippy-driver"),
    (Role::Tool, Kind::Test, "
        web-test-runner: wtr web-test-runner
        pytest: pytest py.test pytest-watch ptw
        jest vitest playwright cypress mocha ava karma tox nox rspec phpunit"),
    (Role::Lsp, Kind::Lsp, "
        tsserver: typescript-language-server tsserver vtsls typingsinstaller
        rust-analyzer: rust-analyzer rust-analyzer-proc-macro-srv
        pyright: pyright pyright-langserver
        basedpyright: basedpyright basedpyright-langserver
        svelte: svelteserver
        eslint: eslintserver
        gopls pylsp clangd ccls zls nil nixd jdtls solargraph ruby-lsp omnisharp tinymist texlab marksman terraform-ls
        elixir-ls ocamllsp sourcekit-lsp docker-langserver"),
    (Role::Tool, Kind::Service, "
        postgres: postgres postmaster
        mysql: mysqld mariadbd
        redis: redis-server
        valkey: valkey-server
        mongodb: mongod
        nats: nats-server
        clickhouse: clickhouse clickhouse-server
        surrealdb: surreal
        typesense: typesense-server
        mailpit: mailpit mailhog
        docker: docker podman dockerd containerd buildkitd com.docker.backend
        docker compose: docker-compose podman-compose
        colima: colima limactl
        php-fpm memcached minio etcd meilisearch qdrant temporal nginx traefik ollama llama-server sccache watchman
        adb"),
];

/// A tool people know by name. `rest` are the arguments after it.
fn tool(name: &str, rest: &[&str]) -> Option<Class> {
    let verb = rest.iter().find(|a| !a.starts_with('-') && !a.starts_with('+')).copied().unwrap_or("");
    let has = |flag: &str| rest.iter().any(|a| a.starts_with(flag));
    // Some are one thing or another, depending on what they are told to do.
    let (role, kind, label) = match (name, verb) {
        ("cargo", _) => return cargo(verb),
        ("go", "run") => (Role::Runner, Kind::Build, "go run"),
        ("go", "test") => (Role::Tool, Kind::Test, "go test"),
        ("go", "build" | "install" | "vet" | "generate") => (Role::Tool, Kind::Build, "go build"),
        ("turbo", _) if rest.contains(&"daemon") => (Role::Tool, Kind::Build, "turbo daemon"),
        ("docker" | "podman", "compose") => (Role::Tool, Kind::Service, "docker compose"),
        ("webpack" | "webpack-cli", "serve" | "server") => (Role::Tool, Kind::Server, "webpack"),
        ("rspack", "serve" | "dev") => (Role::Tool, Kind::Server, "rspack"),
        ("esbuild", _) if has("--service") || has("--ping") => (Role::Helper, Kind::Build, "esbuild"),
        ("esbuild", _) if has("--serve") => (Role::Tool, Kind::Server, "esbuild"),
        ("tsc" | "tsgo", _) if has("--lsp") => (Role::Lsp, Kind::Lsp, "tsgo"),
        ("ruff", "server") => (Role::Lsp, Kind::Lsp, "ruff"),
        ("ty", "server") => (Role::Lsp, Kind::Lsp, "ty"),
        ("biome", "lsp-proxy" | "__run_server") => (Role::Lsp, Kind::Lsp, "biome"),
        ("taplo", "lsp") => (Role::Lsp, Kind::Lsp, "taplo"),
        ("gleam", "lsp") => (Role::Lsp, Kind::Lsp, "gleam"),
        ("dart", "language-server") => (Role::Lsp, Kind::Lsp, "dart"),
        _ => match TOOLS.iter().find_map(|(role, kind, names)| Some((*role, *kind, find(names, name)?))) {
            Some((role, Kind::Server, label)) if verb == "build" => (role, Kind::Build, label),
            Some(found) => found,
            None => {
                let endings = ["-language-server", "-langserver", "_language_server", "-lsp"];
                let is_lsp = endings.iter().any(|e| name.ends_with(e));
                let lsp = is_lsp.then(|| class(Role::Lsp, Kind::Lsp, name.to_string()));
                return lsp.or_else(|| cargo(name.strip_prefix("cargo-")?));
            }
        },
    };
    Some(class(role, kind, label))
}

fn cargo(verb: &str) -> Option<Class> {
    let build = |verb: &str| class(Role::Tool, Kind::Build, format!("cargo {verb}"));
    Some(match verb {
        "" => return None,
        "run" | "r" => class(Role::Runner, Kind::Build, "cargo run"),
        "watch" => class(Role::Runner, Kind::Build, "cargo watch"),
        "test" | "t" | "nextest" | "bench" | "miri" | "llvm-cov" | "mutants" => {
            class(Role::Tool, Kind::Test, "cargo test")
        }
        "tauri" => class(Role::Tool, Kind::Server, "tauri"),
        "b" => build("build"),
        "c" => build("check"),
        _ => build(verb),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One string, split at blanks. The program file is the first word if that is
    /// a path, else something installed.
    fn of(line: &str) -> Class {
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        let exe = if args[0].starts_with('/') { args[0].clone() } else { format!("/usr/bin/{}", args[0]) };
        classify("", &exe, &args)
    }

    #[test]
    fn names_a_developer_would_say() {
        use Kind::*;
        for (line, label, kind) in [
            ("node /w/node_modules/.bin/vite", "vite", Server),
            ("node /w/node_modules/.bin/../vite/bin/vite.js --port 5174", "vite", Server),
            ("node /w/node_modules/.pnpm/vite@5.4.0/node_modules/vite/bin/vite.js", "vite", Server),
            ("node /w/node_modules/.bin/vite build", "vite", Build),
            ("node /w/node_modules/.bin/next dev -p 3001", "next", Server),
            ("node /w/node_modules/next/dist/server/lib/start-server.js", "next", Server),
            (
                "node --max-old-space-size=8192 --import tsx /w/node_modules/webpack/bin/webpack.js serve",
                "webpack",
                Server,
            ),
            ("node /w/node_modules/webpack/bin/webpack.js --watch", "webpack", Build),
            ("node /w/node_modules/storybook/bin/index.cjs dev -p 6006", "storybook", Server),
            ("node /w/node_modules/@angular/cli/bin/ng.js serve", "angular", Server),
            ("node /w/node_modules/@remix-run/dev/dist/cli.js vite:dev", "remix", Server),
            ("python3 /w/.venv/bin/uvicorn app:app --reload", "uvicorn", Server),
            ("python3 -m uvicorn app:app", "uvicorn", Server),
            ("python3.12 -um http.server 8080", "http.server", Server),
            ("python -mhttp.server", "http.server", Server),
            ("python3 manage.py runserver 0.0.0.0:8000", "django", Server),
            ("python3 manage.py test shop", "django test", Test),
            ("python3 -X dev -W ignore -m flask --app shop run", "flask", Server),
            ("python3 -m debugpy --listen 5678 -m uvicorn app:app", "uvicorn", Server),
            ("python3 -Xfrozen_modules=off -m pytest -x", "pytest", Test),
            ("python3 /w/.venv/bin/ptw", "pytest", Test),
            ("ruby bin/rails server", "rails", Server),
            ("php artisan serve", "laravel", Server),
            ("php -S localhost:8000 -t public", "php -S", Server),
            ("beam.smp -- -root /usr/lib/erlang -extra mix phx.server", "phoenix", Server),
            ("node /w/node_modules/.bin/jest --watch", "jest", Test),
            ("node /w/node_modules/vitest/vitest.mjs", "vitest", Test),
            ("node /w/node_modules/@playwright/test/cli.js test", "playwright", Test),
            ("cargo +nightly test --workspace", "cargo test", Test),
            ("cargo b --release", "cargo build", Build),
            ("cargo clippy", "cargo clippy", Build),
            ("cargo-clippy clippy --all-targets", "cargo clippy", Build),
            ("node /w/node_modules/typescript/bin/tsc -w", "tsc", Build),
            ("node /w/node_modules/typescript/lib/tsserver.js --useInferredProjectPerProjectRoot", "tsserver", Lsp),
            ("node /usr/lib/node_modules/typescript-language-server/lib/cli.mjs --stdio", "tsserver", Lsp),
            ("/home/u/.cargo/bin/rust-analyzer", "rust-analyzer", Lsp),
            ("gopls -mode=stdio", "gopls", Lsp),
            ("node /w/node_modules/pyright/langserver.index.js --stdio", "pyright", Lsp),
            ("node /x/yaml-language-server --stdio", "yaml-language-server", Lsp),
            ("ruff server", "ruff", Lsp),
            ("ruff check .", "ruff", Build),
            ("nil", "nil", Lsp),
            ("/usr/lib/postgresql/16/bin/postgres -D /var/lib/postgresql", "postgres", Service),
            (
                "java -cp /g/gradle-launcher.jar org.gradle.launcher.daemon.bootstrap.GradleDaemon 8.5",
                "gradle daemon",
                Service,
            ),
            ("docker compose up", "docker compose", Service),
            ("deno run -A main.ts", "main.ts", Other),
            ("deno lsp", "deno lsp", Lsp),
            ("/w/target/debug/deps/api-0123456789abcdef --nocapture", "api tests", Test),
        ] {
            let c = of(line);
            assert_eq!((c.label.as_ref(), c.kind), (label, kind), "{line}");
            assert!(matches!(c.role, Role::Tool | Role::Lsp | Role::Program), "{line}: {:?}", c.role);
        }
    }

    /// The second one would never be found.
    #[test]
    fn no_name_is_in_the_table_twice() {
        let lines = TOOLS.iter().flat_map(|(_, _, names)| names.lines());
        let mut names: Vec<&str> =
            lines.flat_map(|l| l.split_once(": ").map_or(l, |(_, names)| names).split_whitespace()).collect();
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all);
    }

    #[test]
    fn titles_written_over_the_arguments() {
        let title = |exe: &str, text: &str| classify("", exe, &[text.to_string()]);
        for (exe, text, label) in [
            ("/usr/bin/node", "next-server (v15.1.0)", "next"),
            ("/usr/bin/node", "node (vitest 2)", "vitest"),
            ("/usr/bin/ruby3.2", "puma 6.4.2 (tcp://localhost:3000) [shop]", "puma"),
            ("/usr/bin/python3.12", "gunicorn: master [app:app]", "gunicorn"),
            ("/usr/bin/python3.12", "[celeryd: celery@box:MainProcess] -active-", "celery"),
            ("/usr/lib/postgresql/16/bin/postgres", "postgres: 16/main: checkpointer", "postgres"),
            ("/usr/bin/redis-server", "redis-server *:6379", "redis"),
        ] {
            assert_eq!(title(exe, text).label, label, "{text}");
        }
        assert_eq!(title("/usr/bin/node", "npm run dev").role, Role::Launcher);
        assert_eq!(title("/usr/bin/node", "npm exec @upstash/context7-mcp").role, Role::Launcher);
        assert_eq!(title("/usr/bin/node", "claude").role, Role::Agent);
        let chrome = "/opt/google/chrome/chrome";
        assert_eq!(title(chrome, "/opt/google/chrome/chrome --type=renderer --lang=en").role, Role::Part);
        assert_eq!(title("/w/my shop/api", "/w/my shop/api").label, "api");
    }

    #[test]
    fn scripts_and_binaries_go_by_their_own_name() {
        for (line, label) in [
            ("node server.js", "server.js"),
            ("node --watch --env-file .env ./server.mjs", "server.mjs"),
            ("python3 app.py", "app.py"),
            ("python3 -m shop.api", "shop.api"),
            ("node apps/api/src/index.ts", "api"),
            ("node src/index.ts", "index.ts"),
            ("node /home/u/code/shop/dist/index.js", "index.js"),
            ("bun --hot src/server.ts", "server.ts"),
            ("bun run ./serve.ts", "serve.ts"),
            ("/home/u/code/shop/target/debug/shop-api --port 1", "shop-api"),
            ("java -Xmx1g -jar build/libs/shop-1.0.jar", "shop-1.0.jar"),
            ("java -cp a:b com.example.ShopApplication", "ShopApplication"),
            ("dotnet /w/bin/Debug/net8.0/Shop.Api.dll", "Shop.Api"),
            ("node /w/node_modules/some-dev-thing/dist/index.js", "some-dev-thing"),
            ("node /w/node_modules/.bin/some-dev-thing", "some-dev-thing"),
            ("node -e setInterval(()=>{},1)", "node"),
            ("node .", "node"),
            ("python3 pi.py", "pi.py"),
            ("python3 scripts/task.py", "task.py"),
            ("node /home/u/code/gemini/index.js", "index.js"),
        ] {
            let c = of(line);
            assert_eq!((c.role, c.label.as_ref()), (Role::Program, label), "{line}");
        }
        assert_eq!(of("python3 /usr/bin/networkd-dispatcher --run-startup-triggers").role, Role::Unknown);
        assert_eq!(of("/home/u/.local/bin/mybot").role, Role::Unknown);
    }

    #[test]
    fn where_an_unknown_program_is_kept() {
        for (line, file) in [
            ("python3 -u worker.py --all", Some("worker.py")),
            ("node /w/scripts/build-index.js", Some("/w/scripts/build-index.js")),
            ("node /w/node_modules/some-dev-thing/dist/index.js", Some("/w/node_modules/some-dev-thing/dist/index.js")),
            ("bash ./watch.sh", Some("./watch.sh")),
            ("/w/target/release/crawler --port 1", Some("/w/target/release/crawler")),
            ("java -jar build/shop.jar", Some("build/shop.jar")),
            ("python3 -c while(1):pass", None),
            ("python3 -m shop.worker", None),
            ("bash -c true", None),
        ] {
            assert_eq!(of(line).file.as_deref(), file, "{line}");
        }
    }

    #[test]
    fn agents_in_every_disguise() {
        for (comm, exe, args, label) in [
            ("claude", "/home/u/.local/share/claude/versions/2.1.0", "claude --resume", "claude"),
            (
                "2.1.0",
                "/home/u/.local/share/claude/versions/2.1.0",
                "/home/u/.local/share/claude/versions/2.1.0",
                "claude",
            ),
            ("node", "/usr/bin/node", "node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js", "claude"),
            ("node", "/usr/bin/node", "node /path/to/claude/cli.js", "claude"),
            ("node", "/usr/bin/node", "node --no-warnings /usr/local/bin/gemini", "gemini"),
            ("node", "/usr/bin/node", "node /usr/lib/node_modules/@openai/codex/bin/codex.js", "codex"),
            ("codex", "/x/vendor/codex", "/x/vendor/codex --full-auto", "codex"),
            ("python3", "/usr/bin/python3.12", "/usr/bin/python3 /home/u/.local/bin/aider --model x", "aider"),
            (
                "node",
                "/s/node",
                "/h/.local/bin/cursor-agent /h/.local/share/cursor-agent/versions/2025.09/index.js",
                "cursor-agent",
            ),
            ("node", "/s/node", "node /h/.local/share/cursor-agent/versions/2025.09/index.js", "cursor-agent"),
            ("opencode", "/x/opencode", "opencode serve --port 4096", "opencode"),
            ("node", "/usr/bin/node", "pi", "pi"),
        ] {
            let args: Vec<String> = args.split(' ').map(String::from).collect();
            let c = classify(comm, exe, &args);
            assert_eq!((c.role, c.kind, c.label.as_ref()), (Role::Agent, Kind::Agent, label), "{args:?}");
        }
        assert_eq!(of("claude mcp serve").role, Role::Mcp);
        assert_eq!(of("claude --chrome-native-host").role, Role::Part);
        assert_eq!(of("bash /usr/local/bin/claude").role, Role::Script);
        assert_eq!(of("claude-desktop").role, Role::Outside);
    }

    #[test]
    fn mcp_servers() {
        for (line, label) in [
            ("node /h/.npm/_npx/1a/node_modules/.bin/context7-mcp", "context7-mcp"),
            (
                "node /h/.npm/_npx/1a/node_modules/@modelcontextprotocol/server-github/dist/index.js",
                "modelcontextprotocol/server-github",
            ),
            ("node /h/.npm/_npx/1a/node_modules/@playwright/mcp/cli.js", "playwright/mcp"),
            ("python3 -m mcp_server_git --repository /w", "mcp_server_git"),
            ("node /home/u/code/weather-mcp/build/index.js", "weather-mcp"),
        ] {
            let c = of(line);
            assert_eq!((c.role, c.label.as_ref()), (Role::Mcp, label), "{line}");
        }
        // Working on one is not being one.
        assert_eq!(of("node /home/u/code/weather-mcp/node_modules/.bin/vite").label, "vite");
    }

    #[test]
    fn shells() {
        for line in
            ["bash", "-zsh", "zsh -il", "bash --init-file /usr/share/code/x.sh", "bash -o vi", "fish -C date", "nu"]
        {
            assert_eq!(of(line).role, Role::Shell, "{line}");
        }
        for (line, label) in [
            ("sh -c vite", "sh -c"),
            ("bash -lc true", "bash -c"),
            ("zsh -o errexit -c x", "zsh -c"),
            ("/bin/bash -c source x", "bash -c"),
            ("bash -ic x", "bash -c"),
            ("bash dev.sh", "dev.sh"),
            ("/bin/sh -e ./bin/watch --all", "watch"),
        ] {
            let c = of(line);
            assert_eq!((c.role, c.label.as_ref()), (Role::Script, label), "{line}");
        }
        assert_eq!(of("timeout 60 node x").role, Role::Wrapper);
        assert_eq!(of("node /w/node_modules/.bin/cross-env A=1 vite").role, Role::Wrapper);
    }

    #[test]
    fn launchers_and_runners() {
        for (line, role, label) in [
            ("node /usr/bin/npm run dev", Role::Launcher, "npm"),
            ("node /usr/lib/node_modules/npm/bin/npm-cli.js run dev", Role::Launcher, "npm"),
            ("node /w/.yarn/releases/yarn-4.1.0.cjs dev", Role::Launcher, "yarn"),
            ("node /h/.cache/node/corepack/v1/pnpm/9.1.0/bin/pnpm.cjs dev", Role::Launcher, "pnpm"),
            ("bun run dev", Role::Launcher, "bun"),
            ("bun --bun vite", Role::Launcher, "vite"),
            ("uv run app.py", Role::Launcher, "uv"),
            ("node /w/node_modules/.bin/nodemon server.js", Role::Runner, "nodemon"),
            ("node /w/node_modules/.bin/tsx watch src/index.ts", Role::Runner, "tsx"),
            ("/w/node_modules/turbo-linux-64/bin/turbo dev", Role::Runner, "turbo"),
            ("/h/.cargo/bin/cargo-watch watch -x run", Role::Runner, "cargo watch"),
            ("cargo run --bin api", Role::Runner, "cargo run"),
            ("make dev", Role::Runner, "make"),
            ("/w/node_modules/turbo-linux-64/bin/turbo --skip-infer daemon", Role::Tool, "turbo daemon"),
            ("node /w/node_modules/nx/src/daemon/server/start.js", Role::Tool, "nx daemon"),
            ("node /w/node_modules/nx/dist/src/daemon/server/start.js", Role::Tool, "nx daemon"),
        ] {
            let c = of(line);
            assert_eq!((c.role, c.label.as_ref()), (role, label), "{line}");
        }
    }

    #[test]
    fn helpers_and_browsers() {
        assert_eq!(of("/w/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21.5 --ping").role, Role::Helper);
        assert_eq!(of("/w/node_modules/@esbuild/linux-x64/bin/esbuild --serve=8000 a.ts").kind, Kind::Server);
        assert_eq!(of("node /w/node_modules/jest-worker/build/workers/processChild.js").role, Role::Helper);
        let spawn = ["python3", "-c", "from multiprocessing.spawn import spawn_main; spawn_main(3)"].map(String::from);
        assert_eq!(classify("python3", "/usr/bin/python3", &spawn).role, Role::Helper);

        assert_eq!(of("/opt/google/chrome/chrome https://example.org").role, Role::Outside);
        assert_eq!(of("/opt/google/chrome/chrome --type=renderer --x").role, Role::Part);
        let driven = of("/opt/google/chrome/chrome --headless=new --remote-debugging-port=0");
        assert_eq!((driven.role, driven.label.as_ref()), (Role::Helper, "headless chrome"));
        assert_eq!(of("/h/.cache/ms-playwright/firefox-1450/firefox/firefox -no-remote").role, Role::Helper);
    }

    #[test]
    fn editors_and_what_they_run() {
        assert_eq!(of("/usr/share/code/code /w").role, Role::Editor);
        assert_eq!(of("/usr/share/code/code --type=zygote").role, Role::Part);
        let ts = of("/usr/share/code/code --ms-enable-electron-run-as-node /usr/share/code/resources/app/extensions/node_modules/typescript/lib/tsserver.js");
        assert_eq!((ts.role, ts.label.as_ref()), (Role::Lsp, "tsserver"));
        assert_eq!(of("/usr/share/code/code /usr/share/code/resources/app/out/bootstrap-fork.js").role, Role::Part);
        assert_eq!(of("/h/.vscode-server/bin/1f/node /h/.vscode-server/bin/1f/out/server-main.js").role, Role::Editor);
        assert_eq!(of("nvim src/main.ts").role, Role::Editor);
        assert_eq!(of("/usr/share/code/code /w/index.js").role, Role::Editor);
    }

    /// The names that used to match anywhere in a command line.
    #[test]
    fn no_matching_inside_words() {
        for line in [
            "/usr/bin/vanilla",
            "/usr/bin/google-drive-sync --going",
            "/usr/bin/gnome-calendar",
            "/usr/bin/evolution /home/u/code/vite/readme",
            "/usr/bin/less /home/u/next/jest.config.js",
            "/usr/bin/tail -f vite.log",
            "/usr/bin/git log --grep pytest",
        ] {
            assert_eq!(of(line).role, Role::Unknown, "{line}");
        }
    }
}
