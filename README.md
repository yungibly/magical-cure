# cure

Clears up what coding agents leave behind.

Agents make worktrees and start dev servers. They rarely put anything away. After a
week there are twenty folders, four forgotten Vites and a gigabyte of
`node_modules` for work that was merged on Tuesday. cure shows what can go, says
why, and clears it. It is not a system monitor: for that, use btop.

![The list](assets/list.png)

## What it does

- **One list, by how sure it is.** *Can go*: nothing would be lost. *Gone quiet*:
  untouched for a week, but there is something in it. *In progress*. *Kept*.
- **Knows a squash merge when it sees one.** If the changes are in the base branch,
  the work has landed, whatever the commits are called.
- **Sees who is home.** A worktree with a live agent, an editor or your shell in it
  is never swept.
- **Puts programs where they belong.** `npm run dev`, its shell, node and esbuild
  are one `vite :5173`, in the worktree it runs in.
- **Undo.** Commits, unsaved files and files like `.env` are kept for 30 days.
  `u` brings back the last clearing.
- **A heart** that fills as you clear, and a second of sparkle when you do.

## Install

macOS and Linux, with Homebrew:

```sh
brew install yungibly/tap/cure
```

Or from source with Rust 1.90 or newer:

```sh
cargo install --git https://github.com/yungibly/magical-cure
```

Try it on a pretend machine first, if you like: `cure --demo`.

## Use

`cure` looks at the whole machine, `cure ~/code/shop` at one repo.

| key | |
|---|---|
| `s` | sweep: clear everything in *Can go* |
| `x` | clear this one, or all marked with `space` |
| `enter` | look inside: branch, commits, unsaved files, programs |
| `tab` | every dev program and agent that is running |
| `d` | its diff, in your pager |
| `p` | keep it |
| `t` | delete only its build folders |
| `u` | undo |
| `/` | search: names, branches, programs, `:3000` |
| `?` | the rest |

Nothing happens before you have seen what will, and said yes.

![Clearing work that is only here](assets/sheet-unsaved.png)

## For agents and scripts

`cure help` is one page and all an agent needs.

```sh
cure ls --json          # what is there, and why it can go or not
```

```sh
cure sweep -n           # what a sweep would do
```

```sh
cure sweep -y .         # clear what is safe in this repo
```

```sh
cure stop :5173         # stop whatever listens there
```

A line like this in your `CLAUDE.md` or `AGENTS.md` lets them tidy up after
themselves:

> When your work is merged, run `cure sweep -y .` to clear finished worktrees and
> the servers in them. Never use `--force`.

With `-y`, cure refuses what an agent should not decide: work that is only here, a
worktree with somebody in it, another agent.

## How it decides

A worktree can go if all of this is true: its changes are in the base branch (local
or remote), nothing is unsaved, no hand-made file that git ignores is only here, nor
the output of a notebook that a filter like nbstripout hides from git, no other repo
inside has work in it, git is not in the middle of anything, nobody is in it, and you
have not pinned it. If cure cannot tell, it says so and leaves it.

Looking writes nothing to your repos and uses no network. So "merged" means merged
as far as your last `git fetch` knows.

## Limits

- Linux and macOS.
- Undo does not start stopped programs again. It does not bring back build folders, nor
  clean clones inside a worktree, such as CMake's `_deps`.
- What undo needs is in the repo itself, as refs under `refs/cure`. They are not
  pushed, unless you use `git push --mirror`. Files that git ignores, like `.env`, are
  kept in `~/.local/state/cure` instead, readable only by you.
- An agent cure has never heard of does not protect its worktree. The list is in
  `src/scan/procs/names.rs`.
- On macOS APFS, copy-on-write clones make reported disk sizes approximate, and
  walking `$HOME` may prompt once for folder access.
- Containers are not looked into.

## How it is made

[DESIGN.md](DESIGN.md) says what cure promises, how it should look and sound, and
where things are. Read it before changing anything.
